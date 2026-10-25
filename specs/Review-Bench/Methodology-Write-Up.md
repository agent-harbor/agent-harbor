# Review-Bench: Methodology Write-Up

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ17](Requirements.md#rvb-areq17-every-published-board-links-to-a-dedicated-write-up-of-its-methodology),
[RVB-AREQ6](Requirements.md#rvb-areq6-production-reviews-are-the-primary-evidence-and-answer-does-adversarial-review-help-over-time).

Every published board page links, from a fixed place on the page, to a
dedicated methodology write-up. The write-up is a versioned document, and a
published page of its own, not a footnote or a tooltip on the board. It states,
for the version a snapshot was computed under:

- what a task, a finding and a contestant are, and where each board's data
  comes from: the operator's own production reviews for the operator board,
  and attested contributions for the global board, with the attestation check;
- **that the operator board does not rest on a formal benchmark**, what that
  costs a reader, and the operator's reasons
  ([Data sources § The criticism](Data-Sources.md#the-criticism-and-the-operators-reasons));
- how reviewers were assigned (rotated or operator-chosen), and what
  operator-chosen assignment confounds;
- the review plans and prompts measured, and how slots of one role are shown
  to have faced the same inputs;
- the adjudication: the review supervisor as judge, the definitions of valid
  and invalid and the decision vocabulary (in full) with its version, how
  duplicates and undecided findings are treated and why
  ([Adjudication](Adjudication.md)), and the supervisor checks: blinding, the
  mechanical re-run, the randomized presentation order, the randomized
  family-match effect and what was done about it, later outcomes, and the
  role of optional gold labels;
- **that measurement spends no tokens of its own**, the checks that principle
  rules out, and what their absence costs a reader
  ([Rejected for now](Rejected-For-Now.md));
- the match comparisons: the grading scale and its wording, how ratings are
  fitted, and why defects found later are not attributed to earlier reviews
  ([Match ratings](Match-Ratings.md));
- **that adjudication is fully automated**, and what that cannot settle
  ([Literature § Limits](Literature.md#limits-this-design-cannot-remove));
- the scoring: every formula, $\lambda$ and the range over which the
  orderings hold, the bootstrap, the thresholds for
  `insufficient` and `degraded`, and the ordering rule;
- the measured quality of each supervisor configuration for that version:
  its check results and undecided rates;
- the [integrity rules](Leaderboards.md#integrity-rules), and for the global
  board the noise sources it cannot remove;
- a changelog: what changed between methodology versions and why.

Each snapshot records the methodology version it was computed under. A board
page shows that version beside the link. A change that affects scores (decision
vocabulary, formula, $\lambda$, threshold or supervisor checks) is a new methodology version,
published before or with the first snapshot computed under it. The write-up is
versioned with the scoring code, under `docs/review-bench/methodology/`, so the
version a snapshot names can be read exactly as it was.

The public write-up of the operator board describes the method and the
aggregate. It names no project, in keeping with
[Leaderboards § Visibility](Leaderboards.md#visibility).
