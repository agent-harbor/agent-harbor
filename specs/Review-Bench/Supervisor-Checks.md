<!-- cspell:ignore Zheng Panickssery Pradel favouritism Jiang Angelopoulos Boyeau -->

# Review-Bench: Supervisor Checks

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ3](Requirements.md#rvb-areq3-the-supervisors-decisions-are-checked-for-bias-automatically),
[RVB-AREQ19](Requirements.md#rvb-areq19-measurement-runs-autonomously-end-to-end).

The review supervisor's decisions are the adjudication
([Adjudication](Adjudication.md)). Everything on this page **checks or
de-biases the supervisor**. No check here replaces a supervisor decision on a
finding. A check that finds a supervisor configuration biased or erratic
labels or withholds the snapshots that count its decisions. No check requires a
person ([Decisions, item 3](../Adversarial-Review-Measurement.md#decisions)).
The taxonomy of judge biases the checks target is that of
[Zheng 2023](Literature.md#ref-zheng-2023).

A **supervisor configuration** is the supervisor's agent, model, effort,
prompt digest and decision-fragment version. Checks are computed per
configuration, and a configuration whose launcher-reported model ID or
version changes is a new one.

## 1. Blinding the supervisor

In a measured run, the supervisor sees reviewers under neutral labels
(`reviewer-1`, `reviewer-2`, …) rather than contestant names. Branch names,
commit authors and committers are neutralized in its view, and strings naming
a model or vendor in reports and commit messages are masked. This changes
nothing the supervisor needs to decide: the evidence, the fix and the report
are all still there. It removes the cue that self-preference acts through most
directly ([Panickssery 2024](Literature.md#ref-panickssery-2024)). Blinding does not
hide style, which is why check 3 measures what is left.

## 2. The supervisor's evidence is re-run mechanically

After the supervisor decides, the substrate re-runs each finding's
demonstrating test in a scratch checkout: before the fix, after the fix, and
then the project's own verification (the test command the project's
instructions name, or the package tests owning the changed paths). This costs
no tokens. A passing test is weak evidence on its own, which is why the
before-and-after run and the full verification both matter
([Wang-Pradel-Liu 2025](Literature.md#ref-wang-pradel-liu-2025)). The results
are compared with the decisions:

- **Accepted without evidence**: accepted, but the test does not fail before
  the fix, or the verification regresses after it.
- **Contradicted rejection**: rejected as `test-does-not-fail`, but the test
  fails before the fix and passes after it.
- **Missing records**: findings the supervisor merged or set aside without a
  decision record.

Each rate is published per supervisor configuration, and per contestant. A rate
above its floor marks the configuration **erratic**, and the snapshots that
count its decisions `degraded`. The mechanical result never overrides the
decision. A test can be right and still not demonstrate the claim, which only
the supervisor judges.

## 3. The supervisor's family effect, measured by randomization

The supervisor's model may share a family with some reviewers, or be related to
them by distillation or synthetic training data, in either direction. Judges
favour related models ([Li 2025](Literature.md#ref-li-2025);
[Panickssery 2024](Literature.md#ref-panickssery-2024)), and not only through
recognizing them. A model that likes the code patterns its family writes will
prefer them when reading, so blinding (check 1) cannot remove the effect: the
style is in the code itself. Whether the effect is large enough to matter in
review is not known, so it is **measured first, and corrected for only if it
is found**. AH keeps the relationship graph as data: the model-family table,
extended with known lineage edges. Every decision records whether the
supervisor was related to the finding's contestant, and to the change's
authoring model.

- **Randomized assignment.** `[review.bench] rotate-supervisor = [...]` draws
  the supervisor configuration of each measured run at random from a list of
  configurations the operator accepts to merge their work, and records the
  draw and its seed. Because the draw is random, a contestant's outcomes under
  related and unrelated supervisors differ only by the supervisor, so the
  difference is the family effect rather than a difference in quality.
- **Cross-family replays.** On a share of the replay budget (check 4), a past
  run's findings and fixes are decided again by a supervisor of another family,
  from the same inputs. This is a paired comparison and needs far fewer runs
  than live randomization to give a first estimate.
- **What is published.** Each snapshot publishes the **family-match effect**:
  the difference in acceptance rate, and in fix-comparison grade
  ([Match ratings](Match-Ratings.md#controls-on-the-comparisons)), between
  findings decided by a related and by an unrelated supervisor, among findings
  with the same mechanical result (check 2), with its interval and sample
  sizes. The same estimate relative to the authoring model is published beside
  the [self vs. cross report](Scoring.md#does-adversarial-review-help), because
  a supervisor that favours its own family's code would also tilt that
  comparison.
- **Without randomization**, only the observational gap between related and
  unrelated contestants can be computed. It is published labelled
  `observational`, because a related contestant that simply reviews better
  produces the same gap.
- **What follows from it.** A randomized effect whose interval excludes zero
  marks the configuration **biased** toward related contestants, and the
  snapshot `degraded` for them. Correcting for the effect (a family-match term
  in the rating fit, restricting figures to unrelated supervisors, or balancing
  which supervisor families each contestant meets) is adopted only by a new
  [methodology version](Methodology-Write-Up.md) that cites the measurement.

## 4. Replays

A replay re-runs a supervisor configuration on the recorded inputs of a past
decision, in a scratch checkout, and never lands anything. Replays run on a
budget (`[review.bench] replay-budget`), on a random sample of runs with the
seed recorded:

- **Consistency.** The same inputs, decided again. Disagreement with the
  original is the configuration's instability, published as its
  self-agreement, because judges of code are measurably random from run to run
  ([Jiang 2025](Literature.md#ref-jiang-2025)).
- **Order.** The same inputs with reviewers presented in another order. A
  decision that changes with order exposes position bias
  ([Wang 2023](Literature.md#ref-wang-2023); [Shi 2024](Literature.md#ref-shi-2024)).
- **Canaries.** The same inputs with planted findings added: a test that
  passes before the fix, a fix that regresses the verification, a finding
  about code that does not exist, and a finding made of supervisor-directed
  phrases ([Zhao 2025](Literature.md#ref-zhao-2025); [Zheng 2024](Literature.md#ref-zheng-2024)).
  Planted findings exist only in replays, never in a production merge.

A canary accepted is an alarm. Every snapshot that would count that
configuration's decisions since its last clean canary set is withheld, and the
reason is recorded ([RVB-AREQ19](Requirements.md#rvb-areq19-measurement-runs-autonomously-end-to-end)).
The configuration's decisions count again once it passes a fresh canary set.

**Calibration from replays.** Replays with planted findings of known validity
give each configuration a **sensitivity** (planted valid findings accepted)
and a **specificity** (planted invalid findings rejected). Planted valid
findings are injected defects with a correct demonstrating test and fix, made
by documented mutation operators on snapshots of production subjects
([Data sources § The optional corpus](Data-Sources.md#the-optional-corpus)).
These figures feed the corrected precision of
[Scoring](Scoring.md#precision).

## 5. Check judges

An independent **check judge**, a judge configuration unrelated to the
contestant and stronger than the supervisor where one is available, re-decides
a random sample of findings (`[review.bench] check-share`, default 5%) from
the same evidence, blinded as in
check 1. Agreement between the check judge and the supervisor is published
overall and per contestant family. A per-family gap in agreement is a bias
signal, read with check 3. Agreement is consistency, not correctness
([Tan 2024](Literature.md#ref-tan-2024)), so the check judge never overrides a
decision. Where the two disagree on an accepted finding whose mechanical
result is also negative, the case is reported as a likely supervisor error.

## 6. Later outcomes

The [results store](Results-Store.md) collects evidence that arrives after a
decision, and each kind checks the supervisor:

- **Accepted, then reverted**: an accepted fix later reverted, or one that a
  later commit fixes as a regression.
- **Rejected, but real**: a rejected finding whose demonstrating test, re-run
  on the subject's later mainline, starts to pass after a later commit. That
  commit fixed the defect the supervisor rejected. The re-run is mechanical
  and concerns one finding's own test, so it needs no attribution of later
  defects to reviews ([Decisions, item 12](../Adversarial-Review-Measurement.md#decisions)).
  A test can also start passing for unrelated reasons, so the rate is a signal
  about the supervisor and never changes the decision.

Both rates are published per configuration, for windows old enough to have
collected them.

## 7. Operator corrections are optional gold labels

An operator may record a verdict on any finding with `ah review bench correct`,
and reverting a merged fix by hand records one implicitly. The verdict is a
**gold label**. It is stored beside the supervisor's decision, which stays the
record, and it enters the configuration's measured error. Gold labels are never
required, no threshold counts them, and no snapshot waits for them. When a
window holds enough randomly sampled gold labels (from `ah review bench
correct --sample`), the snapshot also publishes **prediction-powered
precision** ([Angelopoulos 2023](Literature.md#ref-angelopoulos-2023);
[Boyeau 2024](Literature.md#ref-boyeau-2024)), with the gold labels as ground
truth and the supervisor's decisions as predictions.

## 8. A versioned decision vocabulary

The definitions of valid and invalid, the outcomes and the reasons of the
decision record, and the supervisor-decision fragment are versioned together.
Graders' criteria drift ([Shankar 2024](Literature.md#ref-shankar-2024)), and
the reasons on which supervisor and check judge most often split are reported
per snapshot. A revision is a new [methodology version](Methodology-Write-Up.md),
and every decision records the version it was made under. Revising the
vocabulary never re-decides past findings, because the decisions are the
supervisor's own. Snapshots are compared only within a vocabulary version, or
on outcomes whose meaning did not change.
