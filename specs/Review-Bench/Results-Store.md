# Review-Bench: Results Store

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ6](Requirements.md#rvb-areq6-production-reviews-are-the-primary-evidence-and-answer-does-adversarial-review-help-over-time),
[RVB-AREQ7](Requirements.md#rvb-areq7-every-score-is-traceable-to-the-findings-and-decisions-behind-it),
[RVB-AREQ8](Requirements.md#rvb-areq8-the-cost-of-each-contestants-reviews-is-recorded).

Results are append-only records in the daemon database, alongside the account
limits store, so that they can follow the same device-to-server merge path
that [AL-AREQ5](../Account-Limits-Dashboard.md#al-areq5-observations-from-every-device-reach-one-place)
sets up. Production reviews from every device of the operator's fleet
therefore reach one place.

| Record                  | Holds                                                                                                                                                                                                                                                                            |
| ----------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `bench_runs`            | Run ID, source (`production`, `panel`, `shadow`, `corpus`), task or corpus task ID, corpus version where any, subject commit, authoring model where known, resolved plan and its digest, prompt and ah-lib digests, assignment and seed.                                         |
| `bench_contestant_runs` | Run, contestant, role and stage, account (for audit only), launcher-reported model ID, version and effort, outcome, duration, consumption.                                                                                                                                       |
| `bench_findings`        | The [finding record](Adjudication.md#finding-records).                                                                                                                                                                                                                           |
| `bench_decisions`       | Finding, supervisor configuration, its draw and its relatedness to the contestant and the authoring model, outcome (`accepted`, `rejected`, `duplicate`, `undecided`), reason, duplicate link, undecided cause, evidence kind, cluster, decision-vocabulary version, gold label. |
| `bench_checks`          | Per decision or sample: the mechanical re-run results, replay outcomes (consistency, order, canaries), check-judge decisions, and their cost and seeds.                                                                                                                          |
| `bench_outcomes`        | Later evidence about a finding or a reviewed change: the manager's merge decision, reverts of landed fixes, and later re-runs of rejected findings' tests.                                                                                                                       |
| `bench_comparisons`     | Graded fix comparisons and match rankings: the run, the pair, the grade, credit shares, the order shown, and whether it came from the merge, a comparison session or a replay.                                                                                                   |
| `bench_alarms`          | Canary alarms and other automated withholdings, with the supervisor configuration and snapshots affected.                                                                                                                                                                        |
| `bench_snapshots`       | The published snapshot document, its board, and the IDs of every decision it counts.                                                                                                                                                                                             |

Finding text and code excerpts are stored with the visibility of the
repository they came from, and never leave the operator's own AH
installations. The run directory keeps the raw reports and prompts as today,
and the record links to them.

**Retention.** Records are kept for as long as a published snapshot counts
them, so that every snapshot stays explainable
([RVB-AREQ7](Requirements.md#rvb-areq7-every-score-is-traceable-to-the-findings-and-decisions-behind-it)).
Reviewer branches of production runs are kept until their supervisor checks
have run, and the test and fix commits a decision cites are kept with it.

**Comparison over time.** Every record carries the AH version, prompt digests,
decision-vocabulary version and supervisor configuration that produced it. `ah review bench
compare` compares two snapshots on the reviews they share, and a snapshot can
be recomputed from its records under a different $\lambda$ without
re-deciding anything. The commands are in [CLI/review-bench.md](../CLI/review-bench.md).
