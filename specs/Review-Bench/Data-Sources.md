# Review-Bench: Data Sources

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ6](Requirements.md#rvb-areq6-production-reviews-are-the-primary-evidence-and-answer-does-adversarial-review-help-over-time),
[RVB-AREQ9](Requirements.md#rvb-areq9-measurement-never-changes-the-code-under-review-and-never-leaks),
[RVB-AREQ18](Requirements.md#rvb-areq18-production-reviews-record-judgments-from-the-fleets-move-to-agent-harbor).

## Production reviews are the primary source

Every `ah review` run that happens while the operator develops their products
is a task. Its findings become [finding records](Adjudication.md#finding-records)
when the run's collection phase ends. Its supervisor's accept and reject
decisions, which the supervisor makes anyway when it merges, become their
[decision records](Adjudication.md#valid-and-invalid). Measurement adds no
judging pass, and never delays or changes the run's own merge and landing
decision ([RVB-AREQ9](Requirements.md#rvb-areq9-measurement-never-changes-the-code-under-review-and-never-leaks)).

What production gives the measurement, without spending tokens on evaluation:

- **The real distribution.** The reviews are of the operator's own changes, at
  the size, language mix and difficulty the operator actually has.
- **Fresh subjects.** Production changes are new code, written after the
  reviewing models' training cutoffs, so memorized public history cannot pass
  for review skill.
- **The authoring model.** AH's session records name the model that wrote the
  change under review. Every production review is therefore an authored task,
  which is what the [self vs. cross report](Scoring.md#does-adversarial-review-help)
  needs.
- **Matches.** Reviewers of one run reviewed the same subject at the same
  moment. Shared defects, competing fixes and, where a role ran in more than
  one slot, what one contestant found and another missed are facts of that
  run ([Match ratings](Match-Ratings.md), [Scoring § Recall](Scoring.md#recall)).
  Defects found later are not attributed back to the reviews that preceded
  them ([Decisions, item 12](../Adversarial-Review-Measurement.md#decisions)).
- **The verdicts themselves.** The supervisor's decisions and stated reasons
  are the adjudication ([Adjudication](Adjudication.md)), so the operator's
  measure of each finding costs only the structured record the supervisor
  writes beside its merge.

**Comparisons that production can support.** Production reviews are not panel
runs: each reviewer slot ran one contestant, so two contestants rarely reviewed
the same subject in the same role. To keep comparisons fair at no extra cost,
an operator can enable **assignment rotation** (`[review.bench] rotate =
["<contestant>", …]`). The run then fills each reviewer slot with a contestant
drawn at random from that list, and records the draw and its seed. Random
assignment makes per-contestant figures comparable in expectation, across roles
and subjects, without reviewing anything twice. Without rotation, figures are
still published, labelled `assignment: operator-chosen`, and the
[methodology write-up](Methodology-Write-Up.md) says what that confounds.

**How much is checked.** The mechanical re-run of each finding's evidence
costs no tokens and covers every decided finding. Replays and check judges do
cost tokens, so they run on a sampled share under
`[review.bench] replay-budget` and `check-share`, with seeds recorded
([Supervisor checks](Supervisor-Checks.md)). Their cost is recorded separately
from review cost ([RVB-AREQ8](Requirements.md#rvb-areq8-the-cost-of-each-contestants-reviews-is-recorded)).

## The fleet transition

Production decision records start soon after the fleet moves to Agent Harbor,
when the `ai --ah-lite` launcher becomes the default
([Current state](Current-State.md)). Measurement on a host is in one of three
modes, set by `[review.bench] production = "off" | "record" | "check"`:

| Mode     | What it does                                                                                                                                | Needs                                 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------- |
| `off`    | Nothing. Today's behaviour.                                                                                                                 | —                                     |
| `record` | Writes finding records, the run's inputs and the supervisor's decision records. Spends no tokens on measurement beyond the decision record. | The [results store](Results-Store.md) |
| `check`  | As `record`, and runs the [supervisor checks](Supervisor-Checks.md) on each run's decisions.                                                | Replays, canaries and check judges    |

`record` is cheap and is enabled with the move to `ai --ah-lite`, so no
decision from then on is lost. Scores can be computed from `record` data
alone, labelled `checks: none`, because the decisions are the adjudication. The
checks can run later over recorded runs (`ah review bench check --since
<date>`), provided their reviewer branches were retained. A host in `record`
mode therefore configures `keepWorkspaces` to keep reviewer branches until
their checks have run. Snapshots then cover every review since the move, and
the checks catch up behind them.

Runs whose findings no supervisor decides, because they merge mechanically,
are recorded too, with their findings `undecided` / `no-supervisor`
([Adjudication § Undecided findings](Adjudication.md#undecided-findings)).
The transition is the point to set `[review] supervisor = "manager"` on hosts
whose standalone reviews should count.

## The criticism, and the operator's reasons

The operator board does not rest on a formal benchmark. Its reviews were not
chosen to be representative of anything but the operator's own work. Different
models reviewed different subjects unless rotation was on. Ground truth is
sparse and late. And the figures cannot be reproduced by a third party, because
the code is private. A reader is right to say these results lack a formal
benchmark.

The operator accepts that, for two reasons. They do not want to spend tokens
on evaluations, and they want to extract value from review work that already
happens. A benchmark answers a question about a benchmark. The operator's
question is about their own projects, and production reviews are that
distribution. The design compensates where it can: rotation for fair
assignment, automated supervisor checks, recall and ratings from matches, intervals
that carry the supervisor's measured error, and a methodology write-up that states the limits. The
[global board](Leaderboards.md#the-global-board) is where a fixed public task
set matters, and the optional corpus serves it.

## The optional corpus

A curated corpus is small and optional. It serves two purposes only:

1. **Supervisor calibration.** Supervisor replays plant findings of known
   validity ([Supervisor checks § 4](Supervisor-Checks.md#4-replays)). The
   planted findings are generated automatically: documented mutation operators
   inject defects into snapshots of production subjects, each with a correct
   demonstrating test and fix, and each paired with a behaviour-preserving
   decoy of similar size, a test that passes before the fix, and a finding
   about code that does not exist. No reviewer runs on them, so they cost only
   the replays.
2. **The global board's canonical ranking.** Contributors to the global board
   run the same public tasks under the same identifiers
   ([Leaderboards § Noise the global board cannot remove](Leaderboards.md#noise-the-global-board-cannot-remove)).

**Task format.** Each corpus task is a `review-bench-task.v1` TOML file: `id`,
`stratum` (`seeded`, `historical`, `authored`), `repository` (URL or
corpus-local fixture) and `commit`, `subject` (`changes` range, or `codebase`
with `path`s), `reviewers`, `focus`, optional `author` (contestant ID),
optional `ground_truth` entries (path, line range, category, description),
`visibility`, and `public_history`. The last flag marks tasks drawn from public
history that a model may have seen in training, which are reported separately.

**Governance.** The corpus is versioned by content digest, and scores over it
are comparable only within a version or on the shared tasks. It lives in this
repository under `tests/review-bench/corpus/`, versioned with the prompts and
supervisor-decision fragment it calibrates. Fixtures are invented or drawn from repositories
whose licence permits it, and contain no secrets or personal data. The tasks
of the global board's rotating private split are kept out of the repository
until they retire ([Leaderboards § Integrity rules](Leaderboards.md#integrity-rules)).
