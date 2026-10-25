# Review-Bench: Security and Privacy

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ9](Requirements.md#rvb-areq9-measurement-never-changes-the-code-under-review-and-never-leaks),
[RVB-AREQ14](Requirements.md#rvb-areq14-two-leaderboards-rank-models-by-the-quality-of-their-reviews-the-operators-own-and-a-global-one).

- **Reviewer isolation is unchanged.** Reviewer sessions keep the launch
  envelope and credential isolation that `ah review` already applies. Each sees
  only its own agent's credentials.
- **Checks are sandboxed like reviewers.** Replays, mechanical re-runs and
  check judges run in checkouts of their own, after the reviewed run has
  finished, and treat findings as external content. Planted findings exist only
  in replays. A check never writes to a reviewer's branch, a coordinator branch or the
  subject's branches.
- **Eligibility is checked, never assumed.** A contestant, a supervisor and a
  check judge are each checked against the subject repository's account
  routing restrictions before they are planned. An ineligible one is recorded,
  never substituted silently. Replays and check judges of a governed
  repository's findings use only providers its routing allows, and a check
  with no eligible configuration is recorded as not run.
- **Panel runs cannot land.** Panel runs refuse any merge or push policy other
  than `manual`/`never`, and never build a coordinator branch from more than
  one contestant's work. Each contestant has its own coordinator branch, also
  between the stages of a plan, and it never lands on the subject's branches.
- **Nothing private is published.** The contract, the CLI's `--json` score
  output, the REST response and the public board pages are scanned in tests
  for seeded secret strings, seeded source text and seeded project names, and
  must contain none. Breakdowns of the operator board are served only to the
  signed-in operator ([Leaderboards § Visibility](Leaderboards.md#visibility)).
- **Global contributions are aggregates.** An attested instance's contribution
  carries counts and hashes only, and is signed by a key bound to its
  attestation ([Leaderboards § The global board](Leaderboards.md#the-global-board)).
