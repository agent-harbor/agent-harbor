---
status: Draft
last_updated: 2026-11-30
---

# Issue-Hunting Campaigns

> **Status:** ☐ Proposed, 2026-11-09. Serves
> [FBAL-AREQ5](Fleet-Balance.md#fbal-areq5-a-backlog-deficit-can-be-remedied-with-automated-help)
> and
> [FBAL-AREQ10](Fleet-Balance.md#fbal-areq10-a-hunted-finding-is-provisional-until-a-test-demonstrates-it).
> Part of the [Fleet Balance](Fleet-Balance.md) suite. Started by the
> triggers the fleet manager sets up with the operator
> ([Backlog-Remedies.md → Hunt](Backlog-Remedies.md#6-hunt),
> [`ah-lib/guides/Issue-Hunting-Triggers.md`](../../ah-lib/guides/Issue-Hunting-Triggers.md))
> or by hand with [`ah fleet hunt`](../CLI/fleet.md#ah-fleet-hunt); no
> remedy starts one on its own (_amended 2026-11-26_).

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
| `confirmation`      | The workspace's provisional issues that wait for a test, most severe first                                              | Nothing new. A provisional issue becomes `open`, is closed, or is marked as awaiting a decision   |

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
code and the tests. The highest-yield sources are a spec that changed after the
code that implements it, and code that changed after its spec. Sections are
therefore picked in order of the gap between the spec's last change and the
code's last audit, largest first, whichever of the two is the later. A
workspace that has never been audited has no audit dates, and the date the
implementing code last changed stands in for them. Units that the same code
implements are read together.

> [!NOTE]
> In one campaign of the first test drive, the two units whose spec was 66 days
> older than their code gave 14 of its 20 issues, and the unit whose spec had
> changed last gave none.

A scope unit is small enough for one session to read all of it together with
the code it governs. A statement that a short probe of the built software can
settle is settled by running the probe: the finding is then measured, and is
filed `open` with the output.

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

### Confirmation

A `confirmation` campaign hunts nothing. Its scope units are the workspace's
provisional issues that wait for a test, in the order the guide gives: `high`
first, and within one severity security, data loss and silently wrong results
before the rest. It skips an issue that awaits a decision and one that another
session has claimed. Each iteration takes one issue and confirms it as
[Filing and confirmation](#filing-and-confirmation), step 3, describes.
Iterations are grouped by owning repository, so that one build serves several
confirmations.

It is how the issues of a campaign that filed without confirming get their
tests, and how a tracker that already holds provisional issues is worked
down.

## Choosing a campaign

When a campaign starts without its workspace or kind given (a trigger or
`ah fleet hunt start` that leaves them to Agent Harbor), it picks them
(_amended 2026-11-26_: it was the `backlog.hunt` remedy that started it):

1. **Workspace.** Among managed workspaces whose work fits the pool and that have
   not opted out, the one with the highest expected yield. That yield is the
   measured yield of its last campaigns, or the prior for its kinds when it has
   none.
2. **Kind.** A workspace with provisional issues that wait for a test gets a
   `confirmation` campaign first: turning a suspected defect into ready work
   costs less than finding a new one. Otherwise the kind with the highest
   measured yield in that workspace, except that `fleet.balance.hunt.explore`
   (default 0.2) of campaigns go to the kind with the fewest observations, so
   that every kind's yield keeps being measured. A spec changed since the last
   `conformance-audit` puts that audit first.
3. **Scope.** The scope units, seeded as the campaign's open items, are the
   subsystem's spec sections, modules or user stories, ordered as each kind
   describes above.
4. **Budget.** The budget of the execution profile its trigger runs under,
   or `--budget`, in session-hours; without either,
   `fleet.balance.hunt.campaign-budget` (default `8`) (_amended
   2026-11-26_: the fleet-wide hunt budget is removed).

> [!NOTE]
> The budget is also what keeps campaigns inside an account's usage window. The
> first test drive of this lifecycle ran four to six campaigns at once on one
> account's strongest model, and exhausted that account's window three times
> in a day. Each stop ended every running session in the middle of a turn,
> lost the sub-agents that were working, and left the campaigns idle for up to
> eleven hours. What survived each stop was what had been written down:
> ledgers, pushed issues and committed tests.

## Filing and confirmation

A finding moves through four steps. The check and the confirmation are each
done by a session that has not seen the hunter's reasoning. The session that
confirms a finding may go on to fix it.

1. **Check.** A finding made by reading is filed only after a second session
   reaches the same conclusion from the sources. That session is given the
   claim, its citations with the commit they were read at, the bar and the
   guide's kind and severity tables, and none of the hunter's reasoning. It
   reports whether each quote is there as cited, whether anything in the specs,
   the plans, the tests or the code defeats the claim, and whether what remains
   clears the bar: a competent implementer following the text would build
   something that does not work, two implementers would build incompatibly, or
   a user would be harmed. The finding is filed as the checker corrected it. A
   finding the checker did not uphold, or upheld only below the bar, is not
   filed. A checker that can settle the claim by a short run of the software
   does so. A finding it watched fail is filed `open` with that command and
   output, and needs no confirming session.
2. **File as provisional.** The finding is filed with
   `ah agent issue new --status provisional`
   ([Agentic-Issue-Tracking.md → `ah agent issue new`](../Agentic-Issue-Tracking.md#ah-agent-issue-new)),
   which searches for an existing issue first. Its `:source:` names the
   campaign and the iteration, and its `* Confirmation` section says what would
   demonstrate it ([`Issue-Files.md` → The provisional state](../../ah-lib/specs/Issue-Files.md#the-provisional-state)).
   That command is not implemented yet. Until it is, the session writes the
   record by hand as the guide describes.
3. **Confirm with an adversarial test.** The confirming session works from the
   issue and from what the owning repository documents about building and
   testing itself. It writes a test built to make the claimed failure happen,
   watches it fail for the stated reason, and commits the test before doing
   anything else with it. It then records the test under `* Confirmation`,
   corrects the record where the test showed it to be wrong, the severity
   included, and moves the issue to `open`. Only `open` issues are
   [ready](Balance-Model.md#backlog-supply-b). A finding whose behaviour turns
   out to be correct is closed with the reason, which teaches the next
   iteration through the campaign's backlog file, and the spec is clarified
   where it invited the misreading. A finding whose test could not be built or
   run stays provisional, with what stopped the run recorded in it.
4. **Fix against the same test.** The fix session first runs the adversarial
   test at the head it is fixing. It then makes the test pass without weakening
   it, shows that the test fails again with the fix reverted, and lands the
   test with the fix as the regression test.

The steps need different things from the session that runs them, and a campaign
checks for them before its first iteration:

| Step        | Needs                                                                                                                                         |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| Hunt, check | Read access to the workspace's specs, plans and code, with their git history                                                                  |
| File        | Write access to the tracker. Without it the campaign files nothing: its findings go in its report in full and count toward their unit's bound |
| Confirm     | An environment in which the owning repository builds and one of its existing tests runs, and a place for the new test (the next paragraph)    |
| Fix         | What any fix session needs                                                                                                                    |

Until the fix lands, the adversarial test is kept where it cannot turn the
gate red and cannot be lost: in the suite as an expected failure where the test
framework has a marker that keeps the assertion, otherwise on a branch of the
owning repository that the issue names, and otherwise as a patch inside the
issue, when the session may not write to that repository
([`Provisional-Issues.md` → Where the failing test lives](../../ah-lib/guides/Provisional-Issues.md#where-the-failing-test-lives)).

### Who does each step, and when

The steps do not need the same capability, so a campaign names an agent, a
model and an effort for each of three roles. Each key falls back to the
workspace's default agent and model.

| Role      | Keys                                                | What the role needs                                                                      |
| --------- | --------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| Finder    | `fleet.balance.hunt.finder.{agent,model,effort}`    | Reading a spec and its code closely enough to see where they cannot both hold            |
| Checker   | `fleet.balance.hunt.checker.{agent,model,effort}`   | Judging a claim against its sources and finding what defeats it. As strong as the finder |
| Confirmer | `fleet.balance.hunt.confirmer.{agent,model,effort}` | Building a repository, writing one test from a record, running it. A cheaper agent       |

`fleet.balance.hunt.confirm` says when a finding is confirmed:

- `inline` (default): the campaign starts a confirmer for each issue as soon as
  it is filed, and goes on hunting up to the bound while the confirmer works.
  What the confirmer could not work out from the record goes back to the finder,
  which writes its next record accordingly. An issue filed `open` from a
  measurement gets a confirmer too. Its defect is already demonstrated, and the
  confirmer writes the test its fix will owe, so that every issue a campaign
  leaves carries a failing test.
- `deferred`: the campaign files and does not confirm. Its issues wait for a
  [`confirmation`](#confirmation) campaign, or for the fix session that takes
  one and writes the test first. A campaign falls back to `deferred` for a
  repository that it cannot build.

A confirmation that fails on the configured confirmer is not retried on a
stronger agent. What the confirmer could not work out from the record is
recorded as a defect of the record, and the issue stays provisional.

The prompts of the three roles, of the campaign and of the confirmation pass
are the templates under
[`ah-lib/workflows/issue-hunting/`](../../ah-lib/workflows/issue-hunting/README.md).
A project overrides them as it overrides any other workflow template.

> [!NOTE]
> The split is sized from the first test drive of this lifecycle, on eight
> groups of projects of different kinds.
>
> - **Confirmation changed no verdict.** None of the first thirteen
>   confirmations overturned a finding that had passed its check, so
>   confirmation goes to the cheaper agent.
> - **A cheaper confirmer works from the record.** Four findings were
>   confirmed a second time by a cheaper agent from their records as filed:
>   four of four at the first attempt, in about a tenth of the time. For the
>   three whose totals were read from the transcripts, it processed between a
>   fifth and a fourteenth of the input tokens. Its tests had fewer variants
>   and controls. It then confirmed six records that no confirmer had touched,
>   in one to six minutes each. Two of its first tests needed one round of
>   review: one had no control and would have been skipped under a proposed
>   fix, and the other failed under one of the two fixes its record named.
>   Three of four in one repository failed that repository's format check. A
>   cheaper confirmer's answer is therefore reviewed before it is accepted.
> - **The check is where findings were dropped and corrected,** so it keeps
>   the stronger agent. It dropped 2 of the first 19 findings it was given and
>   corrected most of the others.
> - **An unbounded check costs as much as a large part of the campaign.** Each
>   check by the strongest model at its highest effort made 54 to 105 tool
>   calls, re-read 8 to 17 million tokens of its own context and took 8 to 23
>   minutes. In one campaign six checks read 67 million cached tokens, against
>   77 million for everything the campaign session did itself, including a
>   first reading of all six scope units that took 12 million. In another,
>   four checks read 62 million cached tokens and four confirmations by the
>   cheaper agent read 4 million. The check template therefore bounds a check
>   to one claim.
> - **A cheaper checker reached the same verdicts and lost corrections.** The
>   same six prompts were replayed on a cheaper model. The filing decision,
>   the severity and the status came out the same for all six, at 3% of the
>   cached tokens and 4% of the time. Where the stronger checker had corrected
>   a claim, the cheaper one found fewer than half of the corrections, and it
>   left quotes unchecked in two answers. Neither model refused any of the six
>   claims, so the comparison does not show whether a cheaper checker would
>   refuse a false one.

What the adversarial test is depends on the campaign kind:

| Kind                | What confirms a finding                                                                                                                                                                           |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `spec-review`       | A check over the documents, where a program can detect the defect. Otherwise the checking session's reading and the operator's decision on the proposed spec change ([Spec review](#spec-review)) |
| `conformance-audit` | A test in the repository that owns the behaviour, holding the code to the spec statement                                                                                                          |
| `review-sweep`      | A test that makes the reported defect happen                                                                                                                                                      |
| `test-gap`          | A mutation of the code that the existing suite does not catch. The missing test is the fix                                                                                                        |
| `qa-session`        | The recorded failure. It was measured rather than read, so it is filed `open` with no provisional stage, and its reproduction becomes the regression test when it is fixed                        |

`fleet.balance.hunt.max-unconfirmed` (default 10) bounds the provisional
issues that wait for a test per scope unit. While the issues filed from one
unit that still wait for a test number the bound, no iteration examines that
unit again, so a unit is not reviewed again while its earlier findings are
being addressed. The bound does not limit how many findings are filed or
confirmed. An issue's `:source:` names the iteration that filed it, and so the
unit the count belongs to. When every unit left to examine is at the bound,
the campaign confirms instead of hunting, or stops if its confirmation is
deferred.

An issue that waits on the operator's decision carries the words
`awaiting decision` in its status, whether it is provisional or has been
demonstrated and is `open` with its fix waiting on a choice. Such issues are
counted separately, because they wait on a person and no iteration can clear
them. A campaign holds at most `fleet.balance.hunt.max-awaiting-decision`
(default 5) of them. While it is
at that bound it starts no `spec-review` iteration, and the balance model
reports the questions as
[waiting on the operator](Balance-Model.md#backlog-supply-b).

A finding that awaits a decision and passes its check while the campaign is at
`max-awaiting-decision` waits in the campaign's backlog file and is filed when
a place frees. The backlog file is also the campaign's ledger: what each
iteration read and at which commit, and the step each finding has reached. It is written as the campaign goes, so that
an interrupted campaign resumes where it stopped.

A confirmation claim carries its date
(`provisional (confirming: <pointer>, <date>)`). A session that stops removes
its claim, and the campaign releases a claim whose session has ended.

> [!NOTE]
> The check before filing and the bounds are sized from measurements. The first
> application of this lifecycle reviewed a 428-document specification corpus
> with 19 parallel reviewers and filed 351 provisional issues in one day. Two
> days later none was confirmed. Nothing selected provisional issues for
> confirmation, 92% of them cited specification text alone, and 41% could not
> proceed until someone decided which of two statements governed. The owner of
> that project recorded decisions in rounds of three to five, which is where
> the default for `max-awaiting-decision` comes from. When five of those issues
> were later taken up for confirmation, no record was enough to work from. Of
> 349 records, 339 carried a confirmation sentence shared with every finding
> of their kind, and 84% gave the confirmer no statement to judge a test
> against. Each confirmation by the strongest model took 25 to 50 minutes and
> about half a million tokens.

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

A finding counts for the campaign that filed it, whichever session confirms
it: its `:source:` names that campaign. A campaign whose confirmation is
deferred has no yield of its own until a `confirmation` campaign has worked
through its issues. Until then it is held by its budget and by
`max-unconfirmed` on each scope unit, and it stops when fewer than half of the
findings it sent to the check were upheld over the same window. A `confirmation` campaign's yield is the issues it
confirmed per session-hour.

The balance history keeps, for each campaign, the session-hours and tokens of
each role with the agent and model that filled it, so that the cost of a
confirmed issue can be compared between ways of staffing the roles.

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
  only after its adversarial test has failed for the seeded reason. No
  iteration examines a scope unit again while `max-unconfirmed` of the issues
  filed from it wait for a test, and every finding that passes its check and
  awaits no decision is filed whatever the count.
- **Confirmation.** A finding whose adversarial test cannot be made to fail is
  closed as rejected and never counted as ready. A finding whose test could not
  be built stays provisional and records why. The checker's and the confirmer's
  prompts contain none of the hunter's reasoning.
- **Decisions.** A finding that waits on the operator's decision is marked
  `provisional (awaiting decision)`, is not counted against
  `max-unconfirmed`, and is reported as waiting on the operator. A campaign at
  `max-awaiting-decision` starts no `spec-review` iteration.
- **Staffing.** With a confirmer configured apart from the finder, each
  confirming session runs the confirmer's agent and model, and the campaign's
  record shows the cost of each role. A confirmation that fails is not
  restarted on another agent.
- **Deferred confirmation.** With `fleet.balance.hunt.confirm = deferred`, a
  campaign files what its checks uphold, starts no confirming session,
  examines no scope unit at the bound again, and stops when no unit is left
  to examine. A `confirmation` campaign then takes those issues most severe
  first, and each one it confirms counts toward the yield of the campaign that
  filed it.
- **Preflight.** A campaign that cannot write to the tracker files nothing and
  reports its findings in full. A confirming session that may not write to the
  owning repository records its test in the issue as a patch.
- **Interruption.** A campaign stopped mid-iteration resumes from its backlog
  file without re-reading what it has covered, and no issue keeps the claim of
  a session that has ended.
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
