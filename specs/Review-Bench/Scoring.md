<!-- cspell:ignore Rogan Gladen operatorname Angelopoulos Boyeau Pereira Zeng stationarity -->

# Review-Bench: Scoring

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ4](Requirements.md#rvb-areq4-each-model-receives-a-score-with-stated-uncertainty),
[RVB-AREQ6](Requirements.md#rvb-areq6-production-reviews-are-the-primary-evidence-and-answer-does-adversarial-review-help-over-time),
[RVB-AREQ8](Requirements.md#rvb-areq8-the-cost-of-each-contestants-reviews-is-recorded).

## Clustering: unique and shared findings

Within one run, the supervisor's `duplicate` decisions link findings of the
same defect, and those links form its defect clusters
([Adjudication § Valid and invalid](Adjudication.md#valid-and-invalid)).
Across contestants of a panel run, whose supervisors decided separately, a
clustering session groups the valid findings from blinded input, so it cannot
favour any contestant. It decides only which findings describe the same
defect, never whether one is valid. A cluster found by exactly one contestant
is that contestant's **unique valid finding**, the direct measure of what a
second reviewer adds. Clusters also give the duplicate counts that
[reviewer coordination](../Code-Review-Agents/Reviewer-Coordination.md#measuring-duplicated-effort)
is measured by, and give the fix comparisons of
[Match ratings](Match-Ratings.md) their pairs.

## Counts

For contestant $c$ over a set of measured reviews $T$:

- $V_c$, $I_c$: valid and invalid findings, by the supervisor's decisions;
  $D_c$: duplicates; $U_c$: undecided findings; $F_c$: failed reviews; $Q_c$:
  unique valid findings; $|T_c|$: reviews it took part in.

Findings are scored by **stage position**. A stage-2 reviewer reviews a tree
that stage 1 already fixed, so its findings are not comparable with those of a
stage-1 reviewer ([Review plans](../Code-Review-Agents/Review-Plans.md#how-plans-meet-measurement)).
Scores are computed per stage position, and the contract and boards draw on
the first stage, or on single-stage plans, unless a snapshot states otherwise.

## Precision

**Raw precision** is the Beta(1, 1) posterior mean of the supervisor's
decisions, reported with its 95% equal-tailed credible interval:

$$\hat p_c = \frac{V_c + 1}{V_c + I_c + 2}$$

Duplicates and undecided findings are excluded from precision and reported
beside it ([Adjudication § Undecided findings](Adjudication.md#undecided-findings)).

**Calibration-corrected precision.** A supervisor's decisions are biased
whenever it errs ([Lee 2025](Literature.md#ref-lee-2025)). The correction uses
the supervisor configuration's sensitivity $se$ and specificity $sp$ from
replays with planted findings
([Supervisor checks § 4](Supervisor-Checks.md#4-replays)). It is the
Rogan–Gladen form, with the interval of Lee et al., which also carries the
uncertainty of the replay sample:

$$p^{*}_c = \operatorname{clamp}_{[0,1]}\left(\frac{\hat p_c + sp - 1}{se + sp - 1}\right)$$

It is reported only when $se + sp - 1 \ge 0.5$. Below that the supervisor is
too weak to correct for, and the snapshot is labelled `degraded`. Raw
precision, the supervisor's own verdict, remains the headline. The correction
assumes that the supervisor errs on real findings as it errs on planted ones,
and the check-judge agreement of
[Supervisor checks § 5](Supervisor-Checks.md#5-check-judges) is published
beside it as the check on that assumption.

**Prediction-powered precision** is published in addition when the window
holds enough randomly sampled gold labels
([Supervisor checks § 7](Supervisor-Checks.md#7-operator-corrections-are-optional-gold-labels)),
default 30 per contestant. It treats the gold labels as ground truth and the
supervisor's decisions as predictions
([Angelopoulos 2023](Literature.md#ref-angelopoulos-2023);
[Boyeau 2024](Literature.md#ref-boyeau-2024)). It is optional, and its absence
never lowers a contestant's confidence label.

**Undecided findings as bounds.** The value score $S_c$ is also published with
every undecided finding counted as valid and then as invalid, as an upper and a
lower bound, beside the undecided rate by cause.

## Recall

Recall is the share of known defects that a contestant's valid findings cover.
It is computed only where the defects are known at the time of the review:

- **Within a match.** Among the contestants that reviewed the same subject in
  the same reviewer role (every panel run, and production runs that ran a role
  in more than one slot), the known defects are the union of their valid defect
  clusters. A contestant's **match recall** is the share of that union it
  found. It depends on who else took part, since a strong co-contestant finds
  defects a weak one would not, so it is compared only over the matches two
  contestants share, with the paired bootstrap below.
- **Against ground truth.** Corpus tasks with known defects give true recall at
  once.

Defects found after the review, in code it covered, are **not** attributed back
to its reviewers. Deciding who reviewed what, in which scope, and whether the
defect was detectable then, is too uncertain to score
([Decisions, item 12](../Adversarial-Review-Measurement.md#decisions)). Recall is
published beside precision and yield, because a model can raise its precision
by reporting only obvious issues ([Pereira 2026](Literature.md#ref-pereira-2026);
[Zeng 2025](Literature.md#ref-zeng-2025)).

## Yield

**Yield** is valid findings per review, $V_c / |T_c|$. **Unique yield** is
$Q_c / |T_c|$. Under operator-chosen assignment, yield is reported per
reviewer role, because the role a contestant filled shapes what it can find.

## The value score and $\lambda$

The headline value score is net useful findings per review:

$$S_c = \frac{V_c - \lambda I_c}{|T_c|}$$

where $\lambda$ is the cost of one invalid finding relative to the value of one
valid finding. An invalid finding costs more than a valid one earns: someone,
or some agent, must read it, check it and dismiss it, and a wrong fix may land.
So $\lambda > 1$. The right ratio cannot be chosen without experience, so
$\lambda$ is configurable (`[review.bench] lambda`), with a **provisional
default of 2**. Every snapshot records the $\lambda$ it used.

**How the collected data informs $\lambda$.** The results store records, per
finding, what dismissing or acting on it cost:

- the supervisor's tokens and turns spent deciding rejected findings, against
  those spent on accepted ones;
- the reviewer's own tokens spent producing findings that were rejected, and
  the merge conflicts their fixes caused;
- accepted findings whose fix was later reverted, with the cost of the revert,
  which is what an invalid finding costs when it slips past the supervisor;
- gold-label corrections, where an operator spent time on a finding.

`ah review bench report lambda` estimates the empirical cost ratio from these
records, with an interval, and shows how each board's orderings change over
$\lambda \in [1, 4]$. Every snapshot publishes the $\lambda$ range over which
its orderings hold. The default changes only by a new
[methodology version](Methodology-Write-Up.md), which cites the report. A
**value per unit of access** divides $S_c$ by the contestant's mean
consumption per review ([RVB-AREQ8](Requirements.md#rvb-areq8-the-cost-of-each-contestants-reviews-is-recorded)),
when that is known.

## Statistical caveats, handled by construction

- **Small samples.** Intervals for yield, unique yield and $S_c$ come from a
  bootstrap over reviews (2,000 replicates by default). Where contestants
  reviewed the same subjects (panel runs, or rotated slots of one run), the
  bootstrap is paired, which makes differences much tighter. A contestant with
  fewer than 20 reviews or fewer than 30 decided findings is labelled
  `insufficient`, and is not ordered against others.
- **Ordering.** Two contestants are ordered on a measure only when the
  bootstrap interval of their difference excludes zero, over the reviews they
  share where they share any. Overlapping marginal intervals neither imply nor
  rule out an order, so the snapshot publishes the orderings explicitly.
- **Assignment.** Figures from rotated assignment and from operator-chosen
  assignment are kept apart. Orderings are drawn from rotated assignment and
  panel runs where they exist. Orderings from operator-chosen assignment alone
  are labelled as such.
- **Subject difficulty.** Results are reported per reviewer role. A model that
  is strong on security review and weak on idioms is visible as such, and is
  not averaged away.
- **Supervisor error.** Corrected precision is published beside raw
  precision. Each supervisor configuration's check results (mechanical
  disagreement, self-agreement, order stability, canaries, check-judge
  agreement, the family-match effect) and the decision-vocabulary
  version travel with every snapshot.
- **Volume gaming.** A contestant that reports many marginal findings raises
  $I_c$, and $\lambda$ charges it for that. Precision and yield are always
  published together, so neither can be read alone.
- **Non-stationarity.** A provider can change a model behind an unchanged name.
  Every contestant run records the launcher-reported model ID and
  agent-software version. A snapshot window that spans a change in either is
  split at the change.

## Does adversarial review help?

The question is a comparison on reviews whose change has a known authoring
model, which every production review has
([Data sources](Data-Sources.md#production-reviews-are-the-primary-source)). A
reviewer from the author's family is **self** review, and one from another
family is **cross** review. `ah review bench report adversarial` states, with
95% bootstrap intervals and the number of reviews:

- the cross minus self difference in valid findings per review, in unique
  valid findings per review, and in match recall where the reviews give it;
- the cross minus self difference in precision, because a cross reviewer that
  finds more but is wrong more often is a different answer;
- the same comparison per reviewer role.

Production reviews in which both a self and a cross reviewer took part give a
paired comparison, and are reported first. The report states an effect size
and its interval, not a bare significance verdict. When the interval spans
zero, it says the evidence cannot yet tell.
