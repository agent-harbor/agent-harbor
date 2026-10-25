<!-- cspell:ignore Plackett Chiang Zheng Panickssery -->

# Review-Bench: Fix Comparisons and Match Ratings

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ20](Requirements.md#rvb-areq20-competing-work-in-the-same-match-is-compared-rating-models-on-quality),
[RVB-AREQ4](Requirements.md#rvb-areq4-each-model-receives-a-score-with-stated-uncertainty).

## A review run is a match

The reviewers of one run reviewed the same subject at the same moment. That
makes a run a **match**: what one contestant found and another missed, and
whose fix of a shared defect was better, are facts of the match, observed
without attributing anything across time
([Decisions, item 12](../Adversarial-Review-Measurement.md#decisions)). This
page adds the comparisons a match supports to the valid and invalid counts of
[Adjudication](Adjudication.md). Validity stays the supervisor's binary
decision. Quality is a separate axis, and a comparison never changes a
finding's outcome.

## Fix comparisons

When two or more contestants fixed the same defect, the supervisor has to
choose what to merge, and may combine the best parts of several fixes. It then
records, beside its decisions, a **graded preference** for each pair of
competing fixes:

| Grade | Meaning                | Score for the first fix |
| ----- | ---------------------- | ----------------------- |
| `+3`  | First clearly better   | 1                       |
| `+2`  | First better           | 5/6                     |
| `+1`  | First slightly better  | 2/3                     |
| `0`   | Equal quality          | 1/2                     |
| `-1`  | Second slightly better | 1/3                     |
| `-2`  | Second better          | 1/6                     |
| `-3`  | Second clearly better  | 0                       |

It also records the **credit share** of each fix in what was merged: which fix
was the base, and which parts came from others. The base fix's finding is
`accepted` and the others stay `duplicate`
([Adjudication](Adjudication.md#valid-and-invalid)), whatever their shares. The grades judge correctness of
the change, its scope, its test, and how well it fits the surrounding code. The
fragment that asks for them is part of the
[decision vocabulary](Supervisor-Checks.md#7-a-versioned-decision-vocabulary),
so the scale and its wording are versioned with it.

The comparisons come only from production runs: reviewers in different slots
fix the same defect, and the supervisor merges one, marks the others
`duplicate`, and grades the fixes as it does so. The supervisor has to choose
between the fixes anyway, so recording the grade adds only its output. No
session runs to produce comparisons: panel runs and comparison sessions were
considered and rejected for now
([Rejected for now § Panel runs](Rejected-For-Now.md#panel-runs-and-shadow-panels)).
The comparisons are therefore sparse and opportunistic, and accumulate slowly.

Overlap and coordination pull in opposite directions:
[reviewer coordination](../Code-Review-Agents/Reviewer-Coordination.md) exists to
remove duplicated fixes, which are exactly what fix comparisons need. Runs with
coordination on give fewer comparisons, and the snapshot reports the
comparison count by coordination model. A comparison between two fixes by the
same contestant is recorded, but enters no rating.

## Match rankings

In a production run that ran more than one contestant in the same reviewer
role ([Contestants](Contestants.md#several-models-in-one-run)), the supervisor
also grades
each pair of contestants' **whole contributions** in that role, on the same
scale. This is the closest analogue of an Arena vote, and it captures what
per-finding counts miss: coverage, the severity of what was found, and the
noise a reviewer created.

## From comparisons to ratings

Ratings are fitted with the **Bradley–Terry** model
([Bradley 1952](Literature.md#ref-bradley-1952)), with a graded result $s$
counted as $s$ of a win and $1-s$ of a loss. All comparisons in a window are
fitted together, by maximum likelihood, rather than by an online Elo update,
whose result depends on the order games arrive in. Chatbot Arena fits
Bradley–Terry rather than online Elo for the same reason
([Chiang 2024](Literature.md#ref-chiang-2024)). Ratings are displayed on the
Elo scale (400 points for 10:1 odds, a reference contestant at 1000) so they
read like Arena mode's.

Two ratings are fitted separately, and never combined into the value score:

- **Fix quality**, from fix comparisons;
- **Match rating**, from match rankings.

Each is published with a bootstrap interval over matches (2,000 replicates by
default) and the number of comparisons behind it. The ordering rule of
[Scoring](Scoring.md#statistical-caveats-handled-by-construction) applies: two
contestants are ordered only when the interval of their rating difference
excludes zero. A contestant with fewer than 30 comparisons, or not connected to
the rest of the comparison graph, is `insufficient` for that rating, because a
rating measured only against a disjoint group is not comparable with the
others.

## Controls on the comparisons

Pairwise LLM judgments carry known biases: order, length and self-preference
([Zheng 2023](Literature.md#ref-zheng-2023); [Shi 2024](Literature.md#ref-shi-2024);
[Panickssery 2024](Literature.md#ref-panickssery-2024)). The controls:

- **Blinded.** Fixes are shown under neutral labels, as in
  [Supervisor checks § 1](Supervisor-Checks.md#1-blinding-the-supervisor).
- **Random order.** Which fix is shown first is drawn at random and recorded
  ([Supervisor checks § 4](Supervisor-Checks.md#4-presentation-order-is-randomized)),
  so an order preference averages out, and the mean grade of the fix shown
  first is published as the configuration's comparison order effect. Grading
  each pair again in the other order was rejected for now, because it spends
  tokens on measurement alone.
- **Mechanical facts beside the diffs.** The supervisor sees, for each fix, the
  mechanical re-run result, the verification result and the diff size, so a
  longer fix is not mistaken for a better one.
- **Family effect.** The supervisor's family affects its grades as it may
  affect its decisions, and is measured the same way
  ([Supervisor checks § 3](Supervisor-Checks.md#3-the-supervisors-family-effect-measured-by-randomization)).

A comparison whose fixes include one the supervisor rejected is still recorded,
but the rejected fix's finding stays invalid. Multi-way rankings, where three or
more fixes compete, are recorded as their pairs. A Plackett–Luce fit of the
full ranking is a possible later refinement, not part of this version.
