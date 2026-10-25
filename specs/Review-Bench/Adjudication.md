# Review-Bench: Adjudication by the Review Supervisor

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ2](Requirements.md#rvb-areq2-every-finding-is-adjudicated-by-the-review-supervisor-yielding-per-model-counts),
[RVB-AREQ3](Requirements.md#rvb-areq3-the-supervisors-decisions-are-checked-for-bias-automatically),
[RVB-AREQ7](Requirements.md#rvb-areq7-every-score-is-traceable-to-the-findings-and-decisions-behind-it).

Findings are adjudicated by the decisions the review supervisor already makes
when it merges the reviewers' work. There is no separate judging pass. The
checks that keep those decisions honest are in
[Supervisor checks](Supervisor-Checks.md).

## How a finding is made

Reviewers both find and fix issues. Each issue is confirmed first by the
reviewer writing a test program that demonstrates the failure. The reviewer
then fixes the issue in its own workspace, commits the test and the fix, and
reports the finding under `fixes_applied` with the test as its verification
([Shared Review Harness](../Code-Review-Agents/Shared-Review-Harness.md)). An
issue the reviewer confirmed but could not fix goes under `blocking_issues`,
with its demonstrating test.

## Finding records

After the collection phase of any measured run, every report entry becomes one
finding record:

| Field        | Source                                                                              |
| ------------ | ----------------------------------------------------------------------------------- |
| `finding_id` | Stable hash of run, contestant, reviewer role and entry index.                      |
| `kind`       | `fix` (`fixes_applied`), `blocking` (`blocking_issues`), `warning` (`warnings`).    |
| `location`   | `path`, and `line` where the entry has one (`fixes_applied` entries carry no line). |
| `claim`      | `description`, plus `evidence` or `suggestion` where present.                       |
| `test_ref`   | The commit and path of the demonstrating test, when the reviewer wrote one.         |
| `fix_ref`    | For `fix`: the reviewer commit(s) touching `path`.                                  |
| `stage`      | The [review plan](../Code-Review-Agents/Review-Plans.md) stage the reviewer ran in. |
| `contestant` | Kept in the record, and withheld from the supervisor in measured runs.              |

A report that fails the schema gate after its nudge budget contributes no
findings. It is counted against its contestant as a **failed review**, a
separate count, so a model that cannot produce a valid report is not scored as
one that found nothing.

## The judge is the review supervisor

The **review supervisor** is the session that decides what of the reviewers'
work enters the final merge. In the long-horizon loop it is the Manager Agent
of Step 4, which that spec already calls the supervisor session: it analyzes
the reviewers' reports and patches, merges them and verifies the result
([Long-Horizon-Task-Execution.md § Manager Agent (Step 4)](../Long-Horizon-Task-Execution.md#manager-agent-step-4)).
Review-bench asks it to record its decision per finding, with its reason, as a
structured **decision record** beside the merge. The prompt asset that asks for
the record is `ah-lib/review-agents/fragments/Supervisor-Decisions.md`,
overridable like every fragment, and the record is validated by the same kind
of schema gate as reviewer reports. Recording the decision is the only addition
to normal operation there.

A standalone `ah review` run has no such step today: its coordinator merge
takes every reviewer branch, and its `smart` loop only resolves conflicts
([CLI/review.md](../CLI/review.md)). Setting `[review] supervisor = "manager"`
gives it one. The review loop then launches a Manager-role supervisor that
decides per finding, merges what it accepts onto the coordinator branch and
writes the decision record. It is the same session that
[hidden coordination](../Code-Review-Agents/Reviewer-Coordination.md#hidden-coordination-a-review-supervisor-watching-condensed-sessions)
uses, when both are on. Without a supervisor, a run's findings are recorded
`undecided` / `no-supervisor` ([§ Undecided findings](#undecided-findings)).

## Valid and invalid

These definitions are the operator's, and are authoritative
([Decisions, item 11](../Adversarial-Review-Measurement.md#decisions)):

- A finding is **valid** when the supervisor accepts it and includes it in the
  final merge.
- A finding is **invalid** when the supervisor rejects the evidence for the
  issue (the demonstrating test), or rejects the fix itself.

The decision record names one outcome and one reason per finding:

| Outcome     | Reasons                                                                                                                                                      | Scored as |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------- |
| `accepted`  | `fix-merged`, `test-merged` (a `blocking` finding whose demonstrating test is merged, marked as an expected failure, for later fixing)                       | valid     |
| `rejected`  | Evidence: `test-does-not-fail`, `test-does-not-demonstrate-claim`, `not-a-defect`, `out-of-scope`. Fix: `fix-incorrect`, `fix-regresses`, `fix-out-of-scope` | invalid   |
| `duplicate` | `same-defect-as` another finding, whose fix was merged instead                                                                                               | neither   |
| `undecided` | See [§ Undecided findings](#undecided-findings)                                                                                                              | neither   |

The reason splits invalid findings into **rejected evidence** and **rejected
fix**, so a model that finds real defects but fixes them badly is visible as
such. Both count as invalid in the headline score, as the definition says.

**Duplicates are neither valid nor invalid.** When two reviewers fixed the same
defect, the supervisor merges one fix and sets the other aside. The set-aside
finding was not rejected on its evidence or its fix, so counting it invalid
would penalize the slower of two correct reviewers, and counting it valid would
contradict "included in the final merge". It is recorded `duplicate`, linked to
the finding it duplicates, excluded from precision, and counted in the
duplicate measures of
[reviewer coordination](../Code-Review-Agents/Reviewer-Coordination.md#measuring-duplicated-effort).
The supervisor's duplicate links also form the defect clusters
([Scoring § Clustering](Scoring.md#clustering-unique-and-shared-findings)).
When it combines parts of several fixes, the base fix's finding is `accepted`
and the others `duplicate`. Which fix was better is recorded separately, as a
graded comparison that never changes these outcomes
([Match ratings](Match-Ratings.md#fix-comparisons)).

**Warnings are advisory.** A `warnings` entry claims no confirmed defect and
carries no demonstrating test. The supervisor may accept or reject it, and it
is scored when it does. Otherwise it is recorded `undecided` with cause
`advisory`.

**Findings without a test.** Some defects admit no test program (design,
maintainability, some concurrency claims). A finding whose reviewer wrote none
is decided by the supervisor on inspection. Its record carries
`evidence: inspection`, and scores are published split by evidence kind.

## Undecided findings

A finding is **undecided** when no supervisor decision covers it. Causes, each
recorded:

- `run-cut-short`: the run ended before the supervisor decided, because it was
  interrupted, crashed, exceeded its budget or was cleaned up;
- `no-supervisor`: the run merged mechanically, with no supervisor configured,
  so nothing was judged;
- `record-missing`: the supervisor merged but its decision record omits the
  finding;
- `advisory`: a warning the supervisor did not decide on.

**While a run can still resume**, its findings are `pending`, not undecided. A
paused or detached run whose supervisor later decides contributes those
decisions then. A pending finding becomes undecided when its run is cleaned up
or after a timeout (`[review.bench] pending-timeout`, default 14 days).

**Undecided findings are excluded from scoring, and never imputed.** The
reasons:

- **Exclusion is unbiased when censoring is unrelated to quality.** A run cut
  short ends for reasons outside any single finding: an operator interrupt, a
  budget, a crash. Under that condition the decided findings are a fair sample
  of all findings, and their precision is the precision.
- **Imputation would invent verdicts.** Any imputation model would be fitted
  on the decided findings, and would add assumptions without adding evidence.
- **Counting them invalid would punish the wrong party.** It would charge a
  model for an interruption or for a supervisor that did not judge.

Exclusion is checked rather than assumed. Every snapshot publishes, per
contestant, the undecided count and rate by cause, and the value score with
undecided findings counted as valid and then as invalid, as bounds. A test
compares undecided rates across contestants on the same runs. A contestant
whose rate differs beyond the interval (for example, a slow model whose runs
are cut short more often) is labelled `degraded`, because its censoring is no
longer unrelated to it. A `record-missing` rate above a floor marks the
supervisor configuration as erratic
([Supervisor checks § 2](Supervisor-Checks.md#2-the-supervisors-evidence-is-re-run-mechanically)).

## Panel runs are supervised too

A [panel run](Panel-Runs.md) never lands anything, but its findings still need
a supervisor's decisions. Each contestant's reviewer branches are therefore
merged by the supervisor onto that contestant's own coordinator branch
(`ah-review/<run-id>/<contestant-slug>`), which never lands on the subject.
The same supervisor configuration decides for every contestant of a panel, so
contestants differ only in what they produced.

**Production findings keep their evidence.** A production review's reviewer
branches are retained until the supervisor checks have run on them
([Data sources § The fleet transition](Data-Sources.md#the-fleet-transition)).
