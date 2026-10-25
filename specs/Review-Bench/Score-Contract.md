# Review-Bench: Score Contract

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ4](Requirements.md#rvb-areq4-each-model-receives-a-score-with-stated-uncertainty),
[RVB-AREQ5](Requirements.md#rvb-areq5-scores-are-published-in-a-stable-documented-contract-for-account-selection),
[RVB-AREQ8](Requirements.md#rvb-areq8-the-cost-of-each-contestants-reviews-is-recorded),
[RVB-AREQ9](Requirements.md#rvb-areq9-measurement-never-changes-the-code-under-review-and-never-leaks).

The contract is a JSON document with schema ID `ah.review-bench.model-scores`,
version `1.0`. It is served by `ah review bench scores --json` and by
`GET /api/v1/review-bench/model-scores`, which returns the current published
snapshot, or a named one with `?snapshot=<id>`. An invented example:

```json
{
  "schema": "ah.review-bench.model-scores",
  "version": "1.0",
  "snapshot_id": "rvb-2026-11-02-0001",
  "generated_at": "2026-11-02T08:00:00Z",
  "window": { "from": "2026-10-05T00:00:00Z", "to": "2026-11-02T00:00:00Z" },
  "board": "operator",
  "sources": ["production"],
  "methodology_version": "1.2",
  "scoring": {
    "function": "net-useful-per-review",
    "lambda": 2.0,
    "orderings_hold_for_lambda": [1.5, 3.0]
  },
  "supervisors": [
    {
      "config_digest": "sha256:9a1e…",
      "decisions": 1310,
      "checks": "full",
      "sensitivity": 0.91,
      "specificity": 0.84,
      "planted_findings": 412,
      "accepted_without_evidence": 0.02,
      "contradicted_rejections": 0.03,
      "missing_records": 0.01,
      "self_agreement": 0.93,
      "order_stability": 0.95,
      "canaries": { "run": 120, "accepted": 0 },
      "check_judge_agreement": 0.89,
      "check_sample": 66,
      "comparison_order_stability": 0.88,
      "family_match_effect": {
        "basis": "randomized",
        "related_decisions": 214,
        "acceptance": { "estimate": 0.02, "low": -0.03, "high": 0.07 },
        "fix_grade": { "estimate": 0.04, "low": -0.02, "high": 0.1 }
      },
      "status": "ok"
    }
  ],
  "decision_vocabulary_version": "3",
  "gold_labels": 0,
  "entries": [
    {
      "contestant": "claude:example-model-a@high",
      "agent": "claude",
      "model": "example-model-a",
      "effort": "high",
      "model_family": "example-family-a",
      "limit_provider": "anthropic",
      "limit_windows": [
        { "window_kind": "rolling_5h", "scope": "" },
        { "window_kind": "weekly", "scope": "" },
        { "window_kind": "weekly", "scope": "example-scope-a" }
      ],
      "reviews": 58,
      "assignment": "rotated",
      "findings": {
        "valid": 141,
        "invalid": 37,
        "duplicate": 9,
        "undecided": 6,
        "failed_reviews": 1
      },
      "invalid_reasons": { "rejected_evidence": 24, "rejected_fix": 13 },
      "undecided_causes": {
        "run-cut-short": 4,
        "no-supervisor": 0,
        "record-missing": 1,
        "advisory": 1
      },
      "precision": {
        "estimate": 0.79,
        "low": 0.73,
        "high": 0.85,
        "corrected": 0.84
      },
      "recall": {
        "estimate": 0.62,
        "low": 0.51,
        "high": 0.72,
        "source": "match",
        "basis": 31
      },
      "yield_per_review": { "estimate": 2.43, "low": 2.05, "high": 2.81 },
      "unique_yield_per_review": { "estimate": 0.71, "low": 0.52, "high": 0.92 },
      "fix_quality": { "rating": 1042, "low": 961, "high": 1124, "comparisons": 64 },
      "match_rating": { "rating": 1018, "low": 913, "high": 1122, "comparisons": 40 },
      "value_score": {
        "estimate": 1.16,
        "low": 0.74,
        "high": 1.55,
        "undecided_bounds": { "low": 0.95, "high": 1.26 }
      },
      "consumption_per_review": {
        "unit": "quota_percent_of_window",
        "window": "weekly",
        "estimate": 0.6,
        "known": true
      },
      "consumption_per_session": {
        "unit": "quota_percent_of_window",
        "window": "weekly",
        "estimate": 0.15,
        "known": true
      },
      "value_per_unit": { "estimate": 1.93, "low": 1.21, "high": 2.6 },
      "confidence": "ok",
      "demand": { "unit": "reviewer_sessions", "window": "weekly", "observed": [84, 77, 91, 80] }
    }
  ],
  "orderings": []
}
```

## Field rules

- **Keying.** `agent` is the canonical agent spelling that prefixes registry
  account IDs (`<agent>:<name>`). `effort` is part of the contestant's identity
  and is absent when the launcher exposes none. `limit_provider` is the limit
  provider of the accounts the measured runs used, in the vocabulary of
  [Account-Limits-Dashboard.md § Terminology](../Account-Limits-Dashboard.md#terminology).
  `limit_windows` lists the `(window_kind, scope)` pairs of
  [§ Window kinds and scopes](../Account-Limits-Dashboard.md#window-kinds-and-scopes)
  that the model's use draws down: the account-wide windows (`scope` `""`) and
  any window scoped to the model. An entry is per contestant, not per account.
  Splitting it across accounts is the consumer's decision.
- **Provenance.** `board` is `operator` or `global`, and a document counts
  decisions from that board's source only. `sources` lists the run sources
  counted (`production`, `panel`, `shadow`, `corpus`). `methodology_version`
  names the [methodology write-up](Methodology-Write-Up.md) version.
  `supervisors` describes each supervisor configuration whose decisions the
  snapshot counts, with the results of its
  [checks](Supervisor-Checks.md): calibration from replays (`sensitivity`,
  `specificity`, `planted_findings`), the mechanical disagreement rates,
  `self_agreement`, `order_stability`, `canaries`, `check_judge_agreement`
  over `check_sample` findings, `comparison_order_stability`, and
  `family_match_effect`: the difference in acceptance rate and in
  fix-comparison grade between related and unrelated supervisors, with their
  intervals, its `basis` (`randomized` or `observational`) and sample size
  ([Supervisor checks § 3](Supervisor-Checks.md#3-the-supervisors-family-effect-measured-by-randomization)).
  `checks` is `full`, `partial` or `none` (decisions from `record` mode whose
  checks have not run yet), and `status` is `ok`, `erratic` or `biased`.
  `decision_vocabulary_version` names the definitions the decisions were made
  under, and `gold_labels` counts the optional operator labels in the window,
  which may be zero.
- **Scoring.** `scoring.lambda` is the $\lambda$ used, and
  `orderings_hold_for_lambda` the range over which the snapshot's orderings
  are unchanged ([Scoring § The value score](Scoring.md#the-value-score-and-lambda)).
- **Assignment.** `assignment` is `rotated`, `panel` or `operator-chosen`
  ([Data sources](Data-Sources.md#production-reviews-are-the-primary-source)).
- **Value.** `value_score` and `value_per_unit` are the two value signals.
  `value_per_unit` is absent when consumption is unknown, and is never filled
  with a guess. `value_score.undecided_bounds` recomputes $S_c$ with every
  undecided finding counted as invalid (`low`) and as valid (`high`).
- **Findings.** `findings` counts the supervisor's outcomes
  ([Adjudication § Valid and invalid](Adjudication.md#valid-and-invalid)).
  `invalid_reasons` splits invalid findings into rejected evidence and
  rejected fixes, and `undecided_causes` names why findings went undecided.
- **Precision and recall.** `precision.estimate` and its interval are the raw
  figure from the supervisor's decisions. `corrected` is the
  calibration-corrected one, absent when the supervisor is too weak to correct
  for. `prediction_powered`, with the number of gold labels behind it, appears
  only when the window holds enough sampled gold labels. `recall` names its
  `source` (`match` or `ground-truth`) and its basis, the number of known
  defects behind it, and is absent when neither exists
  ([Scoring § Recall](Scoring.md#recall)).
- **Ratings.** `fix_quality` and `match_rating` are Bradley–Terry ratings on
  the Elo scale, with bootstrap intervals and the number of comparisons behind
  them ([Match ratings](Match-Ratings.md)). Each is absent when the contestant
  has no comparisons, and carries `"status": "insufficient"` when it has too
  few or is not connected to the comparison graph. `orderings` may order a
  pair on either measure, but never on an `insufficient` rating.
- **Consumption.** `consumption_per_review` covers one contestant's whole part
  in a review, and is the denominator of `value_per_unit`.
  `consumption_per_session` covers one reviewer session. The unit
  `quota_percent_of_window` is percentage points of the account-wide window
  named by `window` (`used_percent` in the account limits store), averaged
  over the accounts the runs used. A provider that reports counts may use its
  own count unit, which `unit` names.
- **Confidence.** `confidence` is `ok`, `insufficient` (below the evidence
  threshold; the estimates are present but must not be used to order models)
  or `degraded` (a counted supervisor configuration is `erratic` or `biased`,
  its correction is too weak, or the contestant's undecided rate differs from
  its peers'). Consumers
  treat anything other than `ok` as no signal. No count of human labels enters
  it.
- **Orderings.** `orderings` lists `{ "higher", "lower", "measure" }` triples,
  by contestant ID, for each pair of `ok` entries whose difference on
  `value_score`, `value_per_unit`, `fix_quality` or `match_rating` excludes
  zero. A pair not listed is not
  ordered, whatever its marginal intervals show.
- **Absence.** A model missing from `entries` has no evidence. The contract
  never carries a fabricated default score.
- **Content.** No source text, file path, finding prose, project name, account
  name or credential appears anywhere in the document
  ([RVB-AREQ9](Requirements.md#rvb-areq9-measurement-never-changes-the-code-under-review-and-never-leaks)).

## Demand: observed only

`demand` reports what AH observed: the reviewer sessions that production
`ah review` runs assigned to the contestant in each of the last windows of the
named kind, most recent first. Multiplying by `consumption_per_session`
expresses it in quota. The contract carries **no forecast**. Forecasting demand
is a separate subsystem, developed independently with the model-access
selection work of
[Credentials-Management.md § Multi-Account Selection Policy](../Credentials-Management.md#multi-account-selection-policy),
whose reset planner names the forecast its _reachable_ guardrail needs
([§ Weekly-Limit Resets and Capacity Planning](../Credentials-Management.md#weekly-limit-resets-and-capacity-planning-provider-gated)).
That subsystem may read `demand.observed` as one of its inputs.

## Stability

Versions are `MAJOR.MINOR`. Minor versions only add optional fields, and
consumers must ignore fields they do not know. Removing or redefining a field
is a major version. Major versions are served side by side (`?version=1`) for
at least one release after the next one appears. The JSON Schema is published
at `schemas/review-bench/model-scores.v1.schema.json`, and a contract test
validates every published snapshot against every schema version it claims to
satisfy.

**What this spec does not decide.** How the selection policy uses these fields
(an additive `review_value` component, a tie-break, or nothing) belongs to
[Credentials-Management.md](../Credentials-Management.md) and its own work.
That work may ask for contract changes through a minor version.
