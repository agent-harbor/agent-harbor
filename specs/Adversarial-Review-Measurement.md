# Adversarial Code-Review Measurement

> **Status:** ☐ Planned. Working name **review-bench**; namespace `RVB`.
> The goals are `[status:proposed]` until the developer gives final approval.
> **No milestones file exists, on purpose.** Milestones are written only after
> that approval. The developer answered the open questions on 2026-10-23 and
> 2026-10-25 ([§ Decisions](#decisions)); every page below reflects those
> answers.

This page is the index of the review-bench specification. It holds the
overview, the terms, the map of pages and the decision record. Each page it
links to governs one topic.

## Overview

Agent Harbor (AH) reviews an agent's work with other agents: `ah review` fans a
change out to specialist reviewers ([CLI/review.md](CLI/review.md)), and the
long-horizon loop hands their reports to the Manager Agent
([Long-Horizon-Task-Execution.md § Manager Agent (Step 4)](Long-Horizon-Task-Execution.md#manager-agent-step-4)).
AH's guidance assumes that a review by a _different_ model finds more real
problems than a review by the model that wrote the code
([Spec-Writing.md § Reviewer diversity and isolation](Spec-Writing.md#reviewer-diversity-and-isolation)).
Operator experience supports this, but nobody has measured it.

Review-bench measures it from the reviews AH already runs while the operator
develops their products. Reviewers find and fix issues, confirming each with a
test that demonstrates the failure. The review supervisor, which merges their
work, is the judge: a finding is valid when the supervisor accepts it into the
final merge, and invalid when it rejects the evidence or the fix. Automated
checks watch the supervisor for bias. Each model is scored from its valid and
invalid counts, with stated uncertainty. Each review run is also a match: the
supervisor grades competing fixes, and models get ratings for the quality of
their work. The
scores are published in a stable contract for the account-selection policy
([Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy)),
and as leaderboards of review quality. The process runs autonomously. People
may correct a verdict, but nothing waits for them.

The same work defines two production features of `ah review` that the
benchmark measures: staged [review plans](Code-Review-Agents/Review-Plans.md),
and [reviewer coordination](Code-Review-Agents/Reviewer-Coordination.md) to
stop concurrent reviewers duplicating each other's work.

## Pages

| Page                                                                 | Governs                                                                                        |
| -------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| [Requirements](Review-Bench/Requirements.md)                         | The authoritative requirements RVB-AREQ1–10, 14, 15 and 17–20                                  |
| [Current state](Review-Bench/Current-State.md)                       | What exists in the tree today, verified at a named commit                                      |
| [Data sources](Review-Bench/Data-Sources.md)                         | Production reviews as the primary source, the fleet transition, the optional corpus            |
| [Panel runs](Review-Bench/Panel-Runs.md)                             | Contestants, identical inputs, supervised non-landing merges, shadow panels, budgets           |
| [Adjudication](Review-Bench/Adjudication.md)                         | Finding records, the supervisor as judge, valid and invalid, undecided findings                |
| [Supervisor checks](Review-Bench/Supervisor-Checks.md)               | The automated checks that detect a biased or erratic supervisor                                |
| [Scoring](Review-Bench/Scoring.md)                                   | Clustering, precision, match recall, the value score and $\lambda$, the "does it help?" report |
| [Match ratings](Review-Bench/Match-Ratings.md)                       | Graded fix comparisons and match rankings, and their Bradley–Terry ratings                     |
| [Results store](Review-Bench/Results-Store.md)                       | The records behind every score, their visibility and retention                                 |
| [Score contract](Review-Bench/Score-Contract.md)                     | `ah.review-bench.model-scores`, the input to account selection                                 |
| [Leaderboards](Review-Bench/Leaderboards.md)                         | The operator and global boards, visibility, attested contributions, integrity rules            |
| [Methodology write-up](Review-Bench/Methodology-Write-Up.md)         | The versioned document every board links to                                                    |
| [Literature](Review-Bench/Literature.md)                             | How the published work on LLM judges shaped the design, its limits, and the references         |
| [Security and privacy](Review-Bench/Security-and-Privacy.md)         | Isolation, eligibility and content rules                                                       |
| [Review plans](Code-Review-Agents/Review-Plans.md)                   | Staged, conditional review configurations (RVB-AREQ16)                                         |
| [Reviewer coordination](Code-Review-Agents/Reviewer-Coordination.md) | The transparent and hidden coordination models and their measurement (RVB-AREQ11–13)           |
| [CLI: `ah review bench`](CLI/review-bench.md)                        | The commands and the flags this work adds to `ah review`                                       |

## Terminology

| Term                     | Meaning                                                                                                                                                                                                                                                                                                         |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Task**                 | One review subject plus everything that fixes what is asked: repository, commit, `changes` range or `codebase` scope, reviewer roles and focus text. A production review is a task, as is a corpus entry.                                                                                                       |
| **Contestant**           | One reviewing configuration being measured: agent software, model and reasoning effort. Written `<agent>:<model>[@<effort>]`, for example `claude:example-model-a@high`. Effort is part of the identity, so `@high` and `@low` are different contestants. The account is recorded, but is not part of identity. |
| **Model family**         | The provider lineage of a model, from a table AH maintains, with known distillation and synthetic-data edges. Relatedness for judging is defined over it.                                                                                                                                                       |
| **Panel run**            | One task reviewed once by each of several contestants, from identical inputs ([Panel runs](Review-Bench/Panel-Runs.md)).                                                                                                                                                                                        |
| **Finding**              | One entry of a reviewer report: a `fixes_applied`, `blocking_issues` or `warnings` element of the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) schema.                                                                                                                                  |
| **Defect cluster**       | The findings, across reviewers, that describe the same underlying problem.                                                                                                                                                                                                                                      |
| **Match**                | One review run seen as a contest: its reviewers reviewed the same subject at the same moment, so what each found, missed and fixed is compared within it ([Match ratings](Review-Bench/Match-Ratings.md)).                                                                                                      |
| **Review supervisor**    | The session that decides what of the reviewers' work enters the final merge, and so judges every finding: the Step-4 Manager, or the Manager-role supervisor of a review run ([Adjudication](Review-Bench/Adjudication.md)).                                                                                    |
| **Check judge**          | A judge configuration, unrelated to the contestant, that re-decides a sample of findings to check the supervisor. It never overrides a decision ([Supervisor checks § 5](Review-Bench/Supervisor-Checks.md#5-check-judges)).                                                                                    |
| **Decision record**      | The supervisor's recorded outcome for one finding (`accepted`, `rejected`, `duplicate`) with its reason. A finding no decision covers is `undecided`.                                                                                                                                                           |
| **Gold label**           | A verdict an operator recorded on a finding. Optional input, never required ([Supervisor checks § 7](Review-Bench/Supervisor-Checks.md#7-operator-corrections-are-optional-gold-labels)).                                                                                                                       |
| **Ground truth**         | Defects a task is known to contain, and changes it is known not to contain, independent of any judge.                                                                                                                                                                                                           |
| **Decision vocabulary**  | The versioned definitions, outcomes and reasons of the decision record ([Supervisor checks § 8](Review-Bench/Supervisor-Checks.md#8-a-versioned-decision-vocabulary)).                                                                                                                                          |
| **Review plan**          | An ordered list of stages, each a set of reviews that run concurrently, with optional conditions ([Review plans](Code-Review-Agents/Review-Plans.md)).                                                                                                                                                          |
| **Coordination model**   | How concurrent reviewers learn about each other: `none`, `transparent` or `hidden` ([Reviewer coordination](Code-Review-Agents/Reviewer-Coordination.md)).                                                                                                                                                      |
| **Board**                | A leaderboard and its data source: the operator board or the global board ([Leaderboards](Review-Bench/Leaderboards.md)).                                                                                                                                                                                       |
| **Score snapshot**       | One published, immutable set of per-contestant scores ([Score contract](Review-Bench/Score-Contract.md)).                                                                                                                                                                                                       |
| **Methodology write-up** | The versioned document every published board links to ([Methodology write-up](Review-Bench/Methodology-Write-Up.md)).                                                                                                                                                                                           |

## Related specifications

- [CLI/review.md](CLI/review.md): `ah review`, its ah-lib workflow and its run
  record. This work extends it, and does not replace it.
- [Code-Review-Agents-Overview.md](Code-Review-Agents/Code-Review-Agents-Overview.md)
  and [Shared-Review-Harness.md](Code-Review-Agents/Shared-Review-Harness.md):
  the reviewer roles, and the report schema findings come from.
- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) and
  [Manager-Agent.md](Manager-Agent.md): the review manager, which supervises the merge and so judges.
- [Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy):
  the consumer of the score contract, and the home of demand forecasting. This
  spec does not edit it.
- [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md): the per-window,
  per-model limit scopes the contract is keyed to.
- [ArenaMode.md](ArenaMode.md): the platform leaderboard the boards join.
- [Sensitive-Store-Key-Custody.md](Sensitive-Store-Key-Custody.md): the
  AgentHarborOS attestation that global contributions rely on.
- [LLM-As-A-Judge.md](../docs/research/Evals/LLM-As-A-Judge.md): the research
  note behind the judging design, with offline copies of the papers.

## Decisions

The developer answered the open questions of the first draft on 2026-10-23.
Each entry records the answer and the pages it changed.

1. **$\lambda$, the cost of an invalid finding.** **RESOLVED.** An invalid
   finding costs more than a valid one earns, so $\lambda > 1$, but the ratio
   cannot be chosen without experience. $\lambda$ is configurable with a
   provisional default of 2, every snapshot records it, and the collected data
   informs it later ([Scoring § The value score](Review-Bench/Scoring.md#the-value-score-and-lambda)).
2. **Contestant identity.** **RESOLVED.** Reasoning effort is part of a
   contestant's identity: `@high` and `@low` are scored separately
   ([§ Terminology](#terminology), [Panel runs](Review-Bench/Panel-Runs.md#contestant-identity)).
3. **Human audit.** **RESOLVED.** There is no human audit requirement, and
   publication never waits for people. Correctness rests on automated
   controls: canaries, a stronger check judge on a sample, and agreement
   checks, which item 11 makes checks on the supervisor rather than a
   separate jury. Operator corrections are optional gold labels, never a
   gate. The process is fully autonomous
   ([RVB-AREQ3](Review-Bench/Requirements.md#rvb-areq3-the-supervisors-decisions-are-checked-for-bias-automatically),
   [Supervisor checks](Review-Bench/Supervisor-Checks.md)).
4. **Corpus.** **RESOLVED.** Production reviews from the operator's own
   product work are the primary data source. A curated corpus is small and
   optional. The spec records the criticism that results lack a formal
   benchmark, and the operator's reasons
   ([RVB-AREQ6](Review-Bench/Requirements.md#rvb-areq6-production-reviews-are-the-primary-evidence-and-answer-does-adversarial-review-help-over-time),
   [Data sources](Review-Bench/Data-Sources.md)).
5. **Demand.** **RESOLVED.** Demand forecasting is a separate subsystem,
   developed independently, and is removed from this spec. The contract
   publishes observed demand only, and links to the forecasting work
   ([Score contract § Demand](Review-Bench/Score-Contract.md#demand-observed-only)).
6. **Production judgments.** **RESOLVED.** Production reviews start recording
   judgments soon after the fleet moves to Agent Harbor, when `ai --ah-lite`
   becomes the default launcher. The spec plans for that transition
   ([RVB-AREQ18](Review-Bench/Requirements.md#rvb-areq18-production-reviews-record-judgments-from-the-fleets-move-to-agent-harbor),
   [Data sources § The fleet transition](Review-Bench/Data-Sources.md#the-fleet-transition)).
7. **Spec structure.** **RESOLVED.** Reviewer coordination has its own spec,
   and the single 1,562-line spec is split into the focused, interlinked pages
   listed in [§ Pages](#pages), per
   [Spec-Driven-Development.md](../ah-lib/guides/Spec-Driven-Development.md).
8. **Plan conditions.** **RESOLVED.** Stages can be conditional, and plan
   configuration is designed to be as expressive as possible
   ([Review plans § Conditions](Code-Review-Agents/Review-Plans.md#conditions-and-control-flow)).
9. **Publishing terms.** **OPEN.** Some providers' terms restrict publishing
   comparative benchmark results. That needs a check before any public edition
   of a leaderboard. No answer yet.
10. **Operator board visibility.** **RESOLVED.** Only the aggregate operator
    leaderboard is public. Per-project views and every other breakdown are
    visible privately to the operator only
    ([Leaderboards § Visibility](Review-Bench/Leaderboards.md#visibility)).

11. **What makes a finding valid, and who judges.** **RESOLVED** by a further
    answer of the same day, which replaces the separate jury design. The judge
    is the review supervisor, the review manager that merges the reviewers'
    work. A finding is valid when the supervisor accepts it and includes it in
    the final merge, and invalid when the supervisor rejects the evidence for
    the issue (the demonstrating test) or rejects the fix. Scores come from the
    decisions and reasons the supervisor already produces. Extra judges,
    canaries and calibration remain only as checks on the supervisor. A
    finding the supervisor never decides on is undecided: excluded from
    scoring, never imputed, with the exclusion itself checked
    ([RVB-AREQ2](Review-Bench/Requirements.md#rvb-areq2-every-finding-is-adjudicated-by-the-review-supervisor-yielding-per-model-counts),
    [Adjudication § Undecided findings](Review-Bench/Adjudication.md#undecided-findings),
    [Supervisor checks](Review-Bench/Supervisor-Checks.md)).

12. **Matches, not attribution across time, and the supervisor's family
    effect.** **RESOLVED** on 2026-10-25. A review run is a match: its
    reviewers saw the same subject at the same moment, so what one found and
    another missed, and whose fix of a shared defect was better, are facts of
    the run. Defects found later are not attributed back to the reviews that
    preceded them, because deciding who reviewed what, in which scope, and
    whether the defect was detectable then is too uncertain to be worth its
    cost. Recall comes from matches and from corpus ground truth. The
    supervisor grades competing fixes and contributions on a scale whose
    midpoint means equal quality, and Bradley–Terry ratings are fitted from
    the grades as a separate axis. Whether a supervisor favours its own
    family's code patterns is measured first, by randomizing the supervisor's
    model, and a correction is adopted only if the effect is found
    ([RVB-AREQ20](Review-Bench/Requirements.md#rvb-areq20-competing-work-in-the-same-match-is-compared-rating-models-on-quality),
    [Match ratings](Review-Bench/Match-Ratings.md),
    [Scoring § Recall](Review-Bench/Scoring.md#recall),
    [Supervisor checks § 3](Review-Bench/Supervisor-Checks.md#3-the-supervisors-family-effect-measured-by-randomization)).

Six requirements are labelled as non-negotiable constraints from the
operator: RVB-AREQ1 (built on `ah review`, with no second review engine),
RVB-AREQ2 (the supervisor as judge, and its definitions of valid and invalid),
RVB-AREQ11 (the fix-first loop in isolated writable workspaces), RVB-AREQ13
(exactly the two coordination models), RVB-AREQ15 (attested TEE instances as
the global board's only source) and RVB-AREQ16 (no second configuration
system). The operator stated RVB-AREQ2's explicitly, in item 11. The planning
agent applied the other labels from the operator's brief, and they await the
developer's confirmation in final approval.

## Implementation Status

| Component                                                            | Status | Page                                                                 |
| -------------------------------------------------------------------- | ------ | -------------------------------------------------------------------- |
| Finding records and judgments on production reviews                  | ☐      | [Data sources](Review-Bench/Data-Sources.md)                         |
| Panel runs and shadow panels                                         | ☐      | [Panel runs](Review-Bench/Panel-Runs.md)                             |
| Supervisor decision records, undecided accounting, supervisor checks | ☐      | [Adjudication](Review-Bench/Adjudication.md)                         |
| Scoring and snapshots                                                | ☐      | [Scoring](Review-Bench/Scoring.md)                                   |
| Fix comparisons and match ratings                                    | ☐      | [Match ratings](Review-Bench/Match-Ratings.md)                       |
| Results store and `ah review bench` read commands                    | ☐      | [Results store](Review-Bench/Results-Store.md)                       |
| Score contract (CLI, REST, JSON Schema, contract test)               | ☐      | [Score contract](Review-Bench/Score-Contract.md)                     |
| Optional calibration corpus                                          | ☐      | [Data sources](Review-Bench/Data-Sources.md)                         |
| Review plans, with conditions                                        | ☐      | [Review plans](Code-Review-Agents/Review-Plans.md)                   |
| Transparent and hidden coordination, and their measurement           | ☐      | [Reviewer coordination](Code-Review-Agents/Reviewer-Coordination.md) |
| Operator and global leaderboards, methodology write-up               | ☐      | [Leaderboards](Review-Bench/Leaderboards.md)                         |
