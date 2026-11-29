<!-- cspell:ignore untampered -->

# Review-Bench Requirements

> **Status:** `[status:proposed]`. These are the operator's goals as stated on
> 2026-10-23, revised by the operator's answers of the same day
> ([Decisions](../Adversarial-Review-Measurement.md#decisions)). They become
> authoritative once the developer gives final approval. Part of
> [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).

The requirements of the two production features this work defines live with
those features: RVB-AREQ11–13 in
[Reviewer coordination](../Code-Review-Agents/Reviewer-Coordination.md#requirements),
and RVB-AREQ16 in [Review plans](../Code-Review-Agents/Review-Plans.md#requirements).

## RVB-AREQ1: One review run can put several models on the same subject, reproducibly

An operator can configure one production `ah review` run to fill its reviewer
slots with different contestants, including more than one contestant in the
same reviewer role. Slots of one role receive the same subject commit, the
same rendered prompts and the same verification instructions, and the run
records those inputs, so a later reader can tell which contestants faced the
same task. Each contestant's findings are recorded separately. The run merges
and lands as it would without measurement. Measurement adds no reviewer
session: several models review one subject only when the operator runs the
review that way for the review's own sake. This is built on the existing
`ah review` workflow and ah-lib review agents, not on a second review engine.
That clause is a **non-negotiable constraint** from the operator's brief.
Rationale: comparisons between models are only fair where they faced the same
task, and a second engine would measure something other than the reviews AH
actually runs. Reviewing a change with several model families is how AH
expects review to find more, so it pays for itself; a session run only to
measure would not ([Decisions, item 13](../Adversarial-Review-Measurement.md#decisions)).
Observed: a run whose slots name N contestants produces N contestants' report
sets, slots of one role carry byte-identical recorded prompt digests, subject
commit and ah-lib digest, and every reviewer session appears under the run in
`ah session children`.

## RVB-AREQ2: Every finding is adjudicated by the review supervisor, yielding per-model counts

The judge is the review supervisor: the review manager that merges the
reviewers' work. Reviewers find and fix issues, and confirm each issue first
with a test program that demonstrates the failure. A finding is **valid** when
the supervisor accepts it and includes it in the final merge. It is
**invalid** when the supervisor rejects the evidence for the issue (the
demonstrating test) or rejects the fix. These definitions, and the supervisor as
judge, are a **non-negotiable constraint** stated by the operator. Scores come
from the accept and reject decisions and the reasons the supervisor already
produces in normal operation, with no separate judging pass. A finding the
supervisor never decides on is recorded as undecided, with its cause, and is
not scored. AH reports per contestant how many of its findings were valid,
invalid, duplicate and undecided. Rationale: the supervisor already weighs
every reviewer's evidence and fix when it merges, so its decisions are the
operator's own measure of a finding's worth, and a second judging pass would
spend tokens on a verdict the operator already has. Observed: for every
measured review, the four counts per contestant sum to the number of its
findings, every decision cites the finding it rules on and states a reason,
and every undecided finding names why.

## RVB-AREQ3: The supervisor's decisions are checked for bias automatically

The supervisor's decisions are checked, never replaced, and the checks spend no
tokens. In measured runs the supervisor does not see which contestant produced
a finding, and sees the reviewers' work in a random, recorded order. Its
decisions are compared with a mechanical re-run of each finding's evidence and
with later outcomes such as reverted fixes. Its preference for contestants
related to its own model is measured by randomizing which configured model
supervises, before any correction for it is adopted. A supervisor
configuration found biased or erratic marks the snapshots that count its
decisions, and one whose accepted-without-evidence rate passes a withholding
floor has them withheld. No human label is required, and none gates
publication. A verdict an operator records is an optional gold label.
Rationale: a supervisor is an LLM judge, and LLM judges favour their own and
related models' outputs and are swayed by order and cues, so its decisions are
only as good as the checks on them. The operator wants the process fully
autonomous, so the checks must not depend on people, and spends tokens only on
work justifiable without the leaderboard, so they must not launch agents.
Observed: each snapshot carries, per supervisor configuration, the
accepted-without-evidence and contradicted-rejection rates, the
presentation-position effect, the later-outcome rates and the family-match
effect with its basis (randomized or observational), with sample sizes. No
check launches an agent session. A snapshot is published with no operator
label in its window.

## RVB-AREQ4: Each model receives a score with stated uncertainty

AH derives a per-contestant score from its valid and invalid counts, using one
documented scoring function. It publishes the score with an uncertainty
interval and a confidence label. A contestant with too little evidence is
labelled as such rather than ranked. Rationale: small samples, uneven task
difficulty and judge error each move a raw ratio enough to reverse a ranking.
Observed: every published score has an interval and a confidence label. Two
contestants are reported as ordered only when the interval of their difference
excludes zero. A contestant below the evidence threshold is published as
`insufficient`.

## RVB-AREQ5: Scores are published in a stable, documented contract for account selection

AH publishes score snapshots in a versioned, documented form. The account
selection initiative can read from it, per model, how valuable that model's
access is, and how much review demand AH observed for that model. The form is
keyed so it can be matched to registry accounts and their per-model limit
windows. Rationale: the account-selection initiative decides how to weigh
accounts. It needs an input it can rely on across releases, not a report meant
for humans. Observed: a snapshot validates against the published schema, a
snapshot from an older minor version still validates against the newer schema,
and every entry's keys resolve to an agent and limit provider of registry
accounts, and to window kinds and scopes of the account limits store.

## RVB-AREQ6: Production reviews are the primary evidence, and answer "does adversarial review help?" over time

The reviews that already happen while the operator develops their products are
the only source of findings and scores. Measurement spends no tokens on
sessions of its own: no curated corpus, replay or check judge
([Decisions, item 13](../Adversarial-Review-Measurement.md#decisions)). Results are stored durably, so they can be compared across time,
models, prompts and AH versions. A report states, with an effect size and an
interval, whether review by a different model family finds more valid defects
than review by the authoring model. The specification and every methodology
write-up acknowledge that these results do not come from a formal benchmark,
and give the operator's reasons. Rationale: the operator does not want to spend
tokens on evaluations, and wants value from review work that already happens.
Production reviews are also the distribution the operator's question is
about. Observed: a snapshot of the operator board counts production reviews
only. A comparison report states the
cross-family minus same-family difference in valid findings per review, with a
confidence interval and the review count behind it. The write-up's limitations
section names the absence of a formal benchmark.

## RVB-AREQ7: Every score is traceable to the findings and decisions behind it

From any published score, an operator can reach the reviews, findings,
supervisor decisions and checks that produced it. Rationale: a score that
cannot be audited cannot be trusted to route spending. Observed: for any
snapshot entry, `ah review bench explain` lists the reviews and decisions that
it counts, and recomputing the score from those records reproduces the
published value.

## RVB-AREQ8: The cost of each contestant's reviews is recorded

For each contestant, AH records what its reviews consumed: wall time, and
tokens or provider quota units where the launcher or the limits store reports
them. The cost of the supervisor checks is recorded separately. The score contract can then
express value per unit of access consumed. Rationale: "how valuable a model's
access is" depends on what a unit of that access buys, not only on its
findings. Observed: each contestant run in the record carries its duration and
its consumption, or an explicit `unknown` for a measure the provider does not
report.

## RVB-AREQ9: Measurement never changes the code under review, and never leaks

Measuring a review adds no change to the subject repository. Mechanical checks
work in checkouts of their own. A production review lands what its own merge
and push policies decide, exactly as it would without measurement. Measurement
never assigns a contestant or a supervisor to a repository whose account
routing forbids its provider. Code, findings and judgments stay in AH's own
stores, with the visibility of the repository they came from. The published
contract carries only aggregates. Rationale: measurement must not create the
changes it measures, must not route private code to a provider the operator
excluded, and must not publish private code through a score feed. Observed:
after the checks, the subject repository's branches are as the reviewed run
left them. An excluded contestant or supervisor is recorded as `ineligible`.
Contract snapshots contain no source text, paths or finding prose.

## RVB-AREQ10: Non-goals

This initiative does not implement or change the account-selection policy, its
weights or the reset planner. It does not forecast demand: forecasting is a
separate subsystem, developed independently. It does not change what any
reviewer role checks. It does not replace `ah review`'s production loop, and it
does not make a curated benchmark its primary instrument. It does not
attribute defects found after a review back to the reviewers that preceded
them. Rationale: each of these has an owner, or the operator has ruled it out;
deciding who reviewed what, and whether a later defect was detectable then, is
too uncertain to be worth its cost. Observed: the selection
tests and reviewer prompt files are unchanged by this initiative's milestones,
except where a milestone states otherwise and the developer approved it.

## RVB-AREQ14: Two leaderboards rank models by the quality of their reviews: the operator's own, and a global one

AH publishes leaderboards that rank models by review quality, using the scores
of RVB-AREQ4. There are two kinds, and their data is never pooled:

- an **operator leaderboard**, computed only from the operator's own work. It
  shows which models review best on the operator's projects, and serves as the
  reference for expert use of agents. Only its aggregate ranking is public.
  Its per-project view and every other breakdown are visible to the operator
  only;
- a **global leaderboard**, computed from contributions of TEE instances
  (RVB-AREQ15).

Every ranking states the evidence behind it: the data source, the supervisor
configurations and their measured error, the review and finding counts, the
intervals, and the board's provenance. Models are ordered only as the scoring
rules allow (RVB-AREQ4). Rationale: the operator wants to know which agents
perform best on their own projects, which a global average cannot say. Their
own work reflects proper, expert use, while TEE data carries noise the operator
cannot control. Pooling the two would lose both answers. Breakdowns by project
can disclose what the operator works on, so they stay private. Observed: the
two boards are published under separate identities, and no snapshot behind one
of them counts a judgment from the other's source. The public operator board
shows the aggregate ranking only. An operator signed in sees the per-project
and per-role views, and an anonymous request for them is refused.

## RVB-AREQ15: The global leaderboard counts only contributions from attested, untampered software

A contribution counts toward the global leaderboard only when it was produced
by a TEE instance whose attestation shows that it ran the published, unmodified
AH bench, supervisor-check and scoring software. Using attested TEE instances as the
global board's only source is a **non-negotiable constraint** stated by the
operator. The contribution leaves the instance as aggregates only, and only
with its owner's consent. No single contributor can dominate a model's
figures. The board states the sources of noise that attestation does not
remove. Rationale: attestation makes data from instances that AH does not
operate trustworthy as to the software, without trusting their operators, while
code under review stays private. It proves nothing about how skilfully the
agents were used or which tasks were chosen, so those have to be bounded and
disclosed separately. Observed: the board rejects a contribution whose
attestation does not verify against a measurement in the published log. A
contribution carries no source text, paths or finding prose. Each model entry
states its number of contributors and the largest contributor's share, which
is capped.

## RVB-AREQ17: Every published board links to a dedicated write-up of its methodology

Every published leaderboard page links to a dedicated, versioned write-up of
the methodology that produced it: data sources, review plans, adjudication,
scoring, measured supervisor quality, integrity rules and known limitations. Every
snapshot names the methodology version it was computed under. Rationale: a
ranking whose method cannot be read cannot be trusted or challenged, and the
operator requires the method to be disclosed. Observed: each board page links
to the write-up, and shows the methodology version of the snapshot displayed.
The write-up version a snapshot names can be retrieved as it was when the
snapshot was published.

## RVB-AREQ18: Production reviews record judgments from the fleet's move to Agent Harbor

Production reviews start producing finding records and judgments soon after
the operator's fleet moves to Agent Harbor, which happens when launching
agents through `ah <agent>` becomes the fleet's default. Nothing in the measurement path
waits for a later phase of this initiative to be built first. Rationale: the
operator wants the measurement to collect evidence from the reviews that the
move makes routine, and every review not recorded is evidence lost. Observed:
within the transition window the milestones define, every production
`ah review` run writes finding records, and every run with a supervisor writes
its decision record.

## RVB-AREQ19: Measurement runs autonomously end to end

From a review's completion to a published snapshot, no step waits for a person:
decision records, supervisor checks, scoring and publication are
automated, and
each has an automated failure path. An automated alarm (for example a supervisor
whose accepted-without-evidence rate passes the withholding floor) withholds the affected snapshot and records why. It never queues
work for a person. Rationale: the operator wants a fully autonomous process,
and a step that waits on people stalls without notice. Observed: on a host with
no operator interaction, reviews flow to published snapshots on schedule, and
every withheld snapshot carries a machine-readable reason.

## RVB-AREQ20: Competing work in the same match is compared, rating models on quality

When several contestants' fixes address the same defect, or several
contestants reviewed the same subject in the same role, the review supervisor
records a graded preference between each pair, on a scale whose midpoint means
equal quality. AH fits ratings from these comparisons, with intervals, as a
separate axis beside the valid and invalid counts, which they never change.
Rationale: duplicates otherwise carry no information, while the supervisor
already chooses between competing fixes and may combine them; a graded
comparison within one run needs no attribution across time, and lets models be
ranked on the quality of their work as well as its validity. Observed: a
snapshot carries, per contestant with enough comparisons, a fix-quality rating
and a match rating with intervals and comparison counts, and each supervisor
configuration's comparison order effect.
