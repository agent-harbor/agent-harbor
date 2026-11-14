---
status: Draft
last_updated: 2026-11-14
---

# Issue-Hunting Campaigns

> **Status:** ☐ Proposed, 2026-11-09. Serves
> [FBAL-AREQ5](Fleet-Balance.md#fbal-areq5-a-backlog-deficit-can-be-remedied-with-automated-help)
> and
> [FBAL-AREQ10](Fleet-Balance.md#fbal-areq10-a-hunted-finding-is-provisional-until-a-test-demonstrates-it).
> Part of the [Fleet Balance](Fleet-Balance.md) suite. Started by the
> `backlog.hunt` remedy ([Backlog-Remedies.md](Backlog-Remedies.md#6-hunt)) or by
> hand with [`ah fleet hunt`](../CLI/fleet.md#ah-fleet-hunt).

## Summary

An **issue-hunting campaign** spends otherwise idle inference and compute on
finding defects in a workspace's software and its specs. The defects become ready
issues for fix sessions. A campaign is a curated-backlog loop
([Long-Horizon-Task-Execution.md → CUSTOM LOOP Strategy](../Long-Horizon-Task-Execution.md#custom-loop-strategy)):
its open items are the scope units to examine, each iteration examines one, and
every finding is filed through [Agentic Issue Tracking](../Agentic-Issue-Tracking.md)
as a **provisional** issue. A provisional issue becomes ready only when an
**adversarial test** demonstrates it, and that test stays as the regression
test once the issue is fixed. A campaign measures its **yield** and stops when
it is no longer finding real issues.

The lifecycle is project-agnostic. It is stated once, for any project and any
tracker, in
[`ah-lib/guides/Provisional-Issues.md`](../../ah-lib/guides/Provisional-Issues.md),
and this specification applies it to campaigns.

## Campaign kinds

| Kind                | Examines                                                                                                                | A finding is                                                                                      |
| ------------------- | ----------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| `spec-review`       | One subsystem's specs, reviewed by independent reviewers as in [Spec-Writing.md](../Spec-Writing.md)                    | A contradiction, a gap, or a statement no test could check, quoting the spec text                 |
| `conformance-audit` | The implementation against the normative statements of its specs, one spec section per iteration                        | A behaviour that differs from the spec, with the spec text and a reproduction or code reference   |
| `review-sweep`      | Code not reviewed since it last changed, with the [review agents](../Code-Review-Agents/Code-Review-Agents-Overview.md) | A defect a reviewer reports and a second, un-primed reviewer confirms                             |
| `test-gap`          | Normative statements without a test, and surviving mutants of existing tests                                            | A missing or vacuous test for a stated behaviour, named with the statement it fails to cover      |
| `qa-session`        | The built software in use: install, the user stories and flows of its PRDs, exploratory use                             | A failure observed while using the software, with steps, the recording and the expected behaviour |

### Spec review

Reuses the refinement loop of `ah spec refine`
([Spec-Writing.md → Specification Refinement Methodology](../Spec-Writing.md#specification-refinement-methodology)).
A finding against design is filed as a spec issue, and a fix is proposed as a
spec change that waits for the operator's approval. A finding against an
authoritative requirement is never filed as work. It becomes a
`requirements.change` question for the operator
([Spec-Writing.md → Findings against authoritative requirements](../Spec-Writing.md#findings-against-authoritative-requirements)).

Most of what a spec review finds is in the text alone: two statements that
cannot both hold, a statement the project has moved past, a behaviour nothing
specifies. No behaviour exists to test, so these findings wait on a decision
rather than on a test. Findings that wait on the same decision share one issue,
which lists each pair of quotes and the answer it proposes, so the operator
answers once. A finding that the code already contradicts is handed to a
`conformance-audit` iteration, which can test it.

### Conformance audit

Each iteration takes one spec section, lists its normative statements and each
authoritative requirement's "Observed" clause, and checks each one against the
code and the tests. The highest-yield source is a spec that changed after the
code that implements it. Sections are therefore picked in order of the time
between the spec's last change and the code's last audit.

### Review sweep

Runs the workspace's configured review agents (`ah review`) over modules in
order of churn since their last review. Each reported defect goes to a second
reviewer that sees only the code and the claim. Only confirmed defects are
filed, because review agents' unconfirmed findings carry a high false-positive
rate ([Adversarial-Review-Measurement.md](../Adversarial-Review-Measurement.md)).

### Test gap

Pairs normative statements with the tests whose names or verification entries
cite them ([Milestones-Files.md → Test Name Requirements](../Milestones-Files.md#test-name-requirements)).
It runs mutation testing on the tests of the statements that are covered
([Milestones-Files.md → High-Assurance Verification & Mutation Testing](../Milestones-Files.md#high-assurance-verification--mutation-testing)).
A statement with no test, or a test that survives a falsifying mutation, is a
finding.

### QA session

An agent uses the software the way its users do, in an isolated environment
built from the workspace's current build:

- **Environment.** A dev VM or sandbox prepared from the workspace's VM recipe
  ([Dev-VM-Sessions.md](../Dev-VM-Sessions.md),
  [Project-VM-Recipes.md](../Project-VM-Recipes.md)), never the operator's own
  desktop session. A pool that needs macOS or Windows runs on an executor of that
  OS.
- **Script.** The user stories and flows of the workspace's PRDs, then
  exploratory use around what they touch: installation, first run, the main
  flows, error paths, upgrade from the previous release.
- **Means.** The interfaces a user has: CLI and TUI through a terminal harness
  ([Testing-External-TUI-Programs.md](../Testing-External-TUI-Programs.md)), web
  pages through browser automation
  ([Browser-Automation](../Browser-Automation/README.md)), and desktop
  applications through computer use
  ([Computer-Use.md](../Computer-Use/Computer-Use.md)).
- **Evidence.** Every finding carries the steps, the session recording, a
  screenshot or terminal capture at the failure, and the spec or PRD text that
  states the expected behaviour. A finding with no stated expectation is filed
  as a proposal for the operator, not as a defect.

## Choosing a campaign

When `backlog.hunt` fires for a pool, it picks the workspace and the kind:

1. **Workspace.** Among managed workspaces whose work fits the pool and that have
   not opted out, the one with the highest expected yield. That yield is the
   measured yield of its last campaigns, or the prior for its kinds when it has
   none.
2. **Kind.** The kind with the highest measured yield in that workspace, except
   that `fleet.balance.hunt.explore` (default 0.2) of campaigns go to the kind
   with the fewest observations, so that every kind's yield keeps being
   measured. A spec changed since the last `conformance-audit` puts that audit
   first.
3. **Scope.** The scope units, seeded as the campaign's open items, are the
   subsystem's spec sections, modules or user stories, ordered as each kind
   describes above.
4. **Budget.** The campaign's share of the hunt budget
   ([Backlog-Remedies.md → Who acts](Backlog-Remedies.md#who-acts)), in
   session-hours.

## Filing and confirmation

A finding moves through four steps. Each is a separate session, so that no
step inherits the reasoning of the one before it.

1. **Check.** A finding made by reading is filed only after a second session,
   given the claim and its citations and none of the hunter's reasoning,
   reaches the same conclusion from the sources. That session also applies the
   bar: a competent implementer following the text would build something that
   does not work, two implementers would build incompatibly, or a user would be
   harmed.
2. **File as provisional.** The finding is filed with
   `ah agent issue new --status provisional`
   ([Agentic-Issue-Tracking.md → `ah agent issue new`](../Agentic-Issue-Tracking.md#ah-agent-issue-new)),
   which searches for an existing issue first. Its `:source:` names the
   campaign and the iteration, and its `* Confirmation` section says what would
   demonstrate it ([`Issue-Files.md` → The provisional state](../../ah-lib/specs/Issue-Files.md#the-provisional-state)).
3. **Confirm with an adversarial test.** The confirming session works from the
   issue alone. It writes a test built to make the claimed failure happen,
   watches it fail for the stated reason, records the test under
   `* Confirmation`, sets the priority and moves the issue to `open`. Only
   `open` issues are [ready](Balance-Model.md#backlog-supply-b). A finding
   whose test cannot be made to fail is closed with the reason, which teaches
   the next iteration through the campaign's backlog file, and the spec is
   clarified where it invited the misreading.
4. **Fix against the same test.** The fix session makes the adversarial test
   pass without weakening it, shows that the test fails again with the fix
   reverted, and leaves it in the suite as the regression test.

What the adversarial test is depends on the campaign kind:

| Kind                | What confirms a finding                                                                                                                                                                           |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `spec-review`       | A check over the documents, where a program can detect the defect. Otherwise the checking session's reading and the operator's decision on the proposed spec change ([Spec review](#spec-review)) |
| `conformance-audit` | A test in the repository that owns the behaviour, holding the code to the spec statement                                                                                                          |
| `review-sweep`      | A test that makes the reported defect happen                                                                                                                                                      |
| `test-gap`          | A mutation of the code that the existing suite does not catch. The missing test is the fix                                                                                                        |
| `qa-session`        | The recorded failure. It was measured rather than read, so it is filed `open` with no provisional stage, and its reproduction becomes the regression test when it is fixed                        |

A campaign holds at most `fleet.balance.hunt.max-unconfirmed` (default 10)
provisional issues at once, so filing never outruns confirmation. While it is at
the bound, its iterations confirm instead of hunting.

> [!NOTE]
> The check before filing and the bound are sized from a measurement. The first
> application of this lifecycle reviewed a 428-document specification corpus
> with 19 parallel reviewers and filed 351 provisional issues in one day. Two
> days later none was confirmed. Nothing selected provisional issues for
> confirmation, 92% of them cited specification text alone, and 41% could not
> proceed until someone decided which of two statements governed.

### Projects the workspace does not own

A workspace may hunt in a third-party project it depends on. Provisional issues
then stay in the workspace's own tracker. Upstream receives only confirmed
defects, filed the way upstream asks, with the adversarial test as the
reproduction and offered as the regression test. The expected behaviour is
taken from upstream's own documentation or from the standard it claims to
implement. A finding with no such source is offered as a proposal.

## Yield and stopping

A campaign's **yield** is its confirmed issues per session-hour, and its
**precision** is confirmed findings over filed findings, both over its last
`fleet.balance.hunt.yield-window` iterations (default 5).

A campaign stops, and records why, when any of these happens:

- its open items are exhausted;
- its budget is spent;
- the backlog deficit it served has cleared;
- its yield stays below `fleet.balance.hunt.yield-floor` (default 0.5 confirmed
  issues per session-hour) for two consecutive windows;
- its precision falls below `fleet.balance.hunt.precision-floor` (default 0.5).
  This also lowers the kind's ranking in that workspace until a later campaign
  of the kind does better.

Yield and precision per workspace and kind are kept with the
[balance history](Balance-Model.md#balance-history). When every kind in a
workspace is below its floor, the workspace has been hunted out for now, and
[`backlog.discover`](Backlog-Remedies.md#7-discover) takes over.

## Testing Strategy

- **Loop.** A campaign over a fixture workspace with seeded defects (a spec
  statement the code violates, an untested statement, a crashing CLI flag) files
  one issue per seeded defect and none for the decoy statements the code
  satisfies.
- **Lifecycle.** A seeded defect is filed `provisional` and counted as ready
  only after its adversarial test has failed for the seeded reason. The
  campaign never holds more provisional issues than its bound.
- **Confirmation.** A finding whose adversarial test cannot be made to fail is
  closed as rejected and never counted as ready. The checker's and the
  confirmer's prompts contain none of the hunter's reasoning.
- **Regression.** The fix of a confirmed seeded defect ships its adversarial
  test. With the fix reverted, the test fails.
- **Third-party scope.** A campaign over a project the workspace does not own
  files its provisional issues in the workspace's tracker and none upstream.
- **Stopping.** With a scripted yield below the floor for two windows, the
  campaign stops with that reason. With precision below its floor, the kind's
  rank drops.
- **QA isolation.** A `qa-session` campaign runs in a VM or sandbox and never
  sends input events to the host desktop.
- **Requirements.** A spec-review finding against an authoritative requirement
  produces a `requirements.change` question and no issue.
