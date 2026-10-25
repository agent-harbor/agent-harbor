<!-- cspell:ignore Rogan Gladen -->

# Review-Bench: Considered and Rejected for Now

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).

This page records measurement designs that were drafted, reviewed and then
rejected by the operator. Each entry says what the idea was, what it would
have given, and what the design does without it, so that a later revision can
reconsider it with its costs known. None of them is part of the design.

## The token principle

The operator spends agent tokens only on activities they can justify without
the leaderboard ([Decisions, item 13](../Adversarial-Review-Measurement.md#decisions)).
Measurement therefore rides on work that happens anyway: production reviews,
and the decisions their supervisor makes when it merges. Beyond that it uses
only checks that cost no tokens: re-running tests, randomizing which
configured model fills a slot or supervises, and randomizing the order in which
work is shown to the supervisor. Every idea below spends tokens on a session
that exists only to measure, and is rejected for that reason, except the last,
which has its own.

## Replays of past runs

**The idea.** Re-run a supervisor configuration on the recorded inputs of a
past decision, in a scratch checkout: the same inputs again (consistency), in
another order (position bias), with **canaries** added (a test that passes
before the fix, a fix that regresses, a finding about code that does not
exist, a finding made of supervisor-directed phrases), with **planted
findings** of known validity made by mutation operators, and decided by a
supervisor of another model family (a paired estimate of the family effect).

**What it would give.** The supervisor's self-agreement and order stability;
an alarm when it accepts a canary; its sensitivity and specificity, and from
them a calibration-corrected precision (the Rogan–Gladen form with the interval
of [Lee 2025](Literature.md#ref-lee-2025)); a fast, paired estimate of the
family effect.

**Without it.** Order bias is measured by randomizing presentation order in
the live merge, and the family effect by randomizing the supervisor's model
([Supervisor checks § 3–4](Supervisor-Checks.md)), both more slowly. Precision
is published as the supervisor's raw figure, with no correction for its error.
Nothing detects a supervisor that a crafted finding could fool, beyond what
the mechanical re-run catches.

## Check judges

**The idea.** A second judge configuration, unrelated to the contestant and
stronger than the supervisor where available, re-decides a random 5% sample of
findings from the same evidence, blinded, and re-grades a sample of fix
comparisons. Agreement is published overall and per contestant family.

**What it would give.** A measure of the supervisor's consistency with an
independent judge, a per-family bias signal, and a check on whether
calibration from planted findings transfers to real ones.

**Without it.** The supervisor is checked against mechanical evidence,
randomization and later outcomes only. Disagreement between judges is not
correctness ([Tan 2024](Literature.md#ref-tan-2024)), so the loss is a
consistency signal rather than ground truth.

## Panel runs and shadow panels

**The idea.** Review one subject once per contestant, from identical,
digest-verified inputs, with each contestant's work merged by the supervisor
onto its own coordinator branch that never lands (an `isolated-merge`
disposition hook). Benchmark runs would run panels over corpus tasks, and
**shadow panels** would attach a sampled sibling panel to production runs. A
**comparison session** would then grade the contestants' competing fixes and
whole contributions, and a blinded clustering session would group their
findings.

**What it would give.** Controlled, paired comparisons on identical subjects,
dense fix comparisons for the [match ratings](Match-Ratings.md), and match
recall for every contestant.

**Without it.** Several models can still review the same subject when the
operator configures a production run that way, for the run's own sake
([Contestants](Contestants.md)). Comparisons come only from those runs and
from duplicates across slots, so they are sparse, and production assignment
needs [rotation](Data-Sources.md#production-reviews-are-the-primary-source) to
be fair.

## A calibration corpus

**The idea.** A small curated corpus of `review-bench-task.v1` tasks under
`tests/review-bench/corpus/`, with seeded, historical and authored strata and
optional ground truth. It would serve supervisor calibration with planted
findings, ground-truth recall, and the global board's canonical ranking on
shared public tasks, with a rotating private held-out split built from changes
made after the measured models' training cutoffs.

**What it would give.** Recall against known defects; a global ranking in which
every contributor ran the same tasks, so task selection could not flatter a
model; equal exposure of every model on the global board.

**Without it.** Recall is match recall only. The global board ranks
contributions from production use, and the task selection a contributor makes
is a disclosed noise source the board bounds but cannot remove
([Leaderboards § The global board](Leaderboards.md#the-global-board)).

## Attributing later defects to earlier reviews

**The idea.** Treat a defect fixed after a review, in code that review covered,
as a miss by its reviewers: decide what each reviewer covered from a scope
record, find the change that introduced the defect from the later fix (by
replaying the fix's regression test against the reviewed tree, or by `git
blame` on the fixed lines), share the blame among reviewers who had it in
scope, and correct for how long each review has been exposed to later
discovery.

**Why rejected.** Not for its tokens. Deciding who reviewed what, in which
scope, and whether the defect was detectable at the time is too uncertain to
be worth its cost, while a review run, as a match, gives comparisons without
attribution ([Decisions, item 12](../Adversarial-Review-Measurement.md#decisions)).
