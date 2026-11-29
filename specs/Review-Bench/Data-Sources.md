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

**Comparisons that production can support.** Each reviewer slot runs one
contestant, so two contestants review the same subject in the same role only
when the operator runs that role in more than one slot
([Contestants](Contestants.md#several-models-in-one-run)). To keep comparisons fair at no extra cost,
an operator can enable **assignment rotation** (`[review.bench] rotate =
["<contestant>", …]`). The run then fills each reviewer slot with a contestant
drawn at random from that list, and records the draw and its seed. Random
assignment makes per-contestant figures comparable in expectation, across roles
and subjects, without reviewing anything twice. Without rotation, figures are
still published, labelled `assignment: operator-chosen`, and the
[methodology write-up](Methodology-Write-Up.md) says what that confounds.

**What is checked costs no tokens.** The mechanical re-run of each finding's
evidence, the randomized order and supervisor, and later outcomes cover every
decided finding, and none launches an agent
([Supervisor checks](Supervisor-Checks.md)). Measurement sessions that would
spend tokens (replays, check judges, panel runs, a calibration corpus) were
considered and rejected for now ([Rejected for now](Rejected-For-Now.md)).

## The fleet transition

Production decision records start soon after the fleet moves to Agent Harbor,
when launching agents through `ah <agent>` becomes the fleet's default
([Current state](Current-State.md)). Measurement on a host is in one of three
modes, set by `[review.bench] production = "off" | "record" | "check"`:

| Mode     | What it does                                                                                                                                | Needs                                 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------- |
| `off`    | Nothing. Today's behaviour.                                                                                                                 | —                                     |
| `record` | Writes finding records, the run's inputs and the supervisor's decision records. Spends no tokens on measurement beyond the decision record. | The [results store](Results-Store.md) |
| `check`  | As `record`, and runs the [supervisor checks](Supervisor-Checks.md) on each run's decisions.                                                | Test runs in scratch checkouts        |

Blinding, randomized presentation order and rotation act while the run
happens, so they apply in both `record` and `check` modes. `check` adds the
mechanical re-run and the later-outcome checks, which can also run afterwards.
`record` is cheap and is enabled with the move to `ah <agent>` launches, so no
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
models reviewed different subjects unless rotation was on. There is no
ground truth. And the figures cannot be reproduced by a third party, because
the code is private. A reader is right to say these results lack a formal
benchmark.

The operator accepts that, for two reasons. They do not want to spend tokens
on evaluations, and they want to extract value from review work that already
happens. A benchmark answers a question about a benchmark. The operator's
question is about their own projects, and production reviews are that
distribution. The design compensates where it can without spending tokens on
measurement: rotation for fair assignment, mechanical and randomized checks
on the supervisor, recall and ratings from matches, intervals, and a
methodology write-up that states the limits. A fixed public task set would
matter most to the [global board](Leaderboards.md#the-global-board), and was
considered and rejected for now
([Rejected for now § A calibration corpus](Rejected-For-Now.md#a-calibration-corpus)).
