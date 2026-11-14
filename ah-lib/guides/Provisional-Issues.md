# Provisional Issues: From a Suspected Defect to a Regression Test

A finding made by reading — a specification review, a code reading, a design audit — is
grounded in quotes, but nobody has watched it fail. Filing it as an ordinary open issue presents
reasoning as an observed defect. Not filing it loses it. A **provisional** issue records the
finding under a status that names what it still lacks: a demonstration.

The demonstration is an **adversarial test**, a test built to make the claimed failure happen.
Once it fails for the stated reason, the issue is confirmed and becomes `open`. The fix is
whatever makes that same test pass, and the test stays in the suite as the **regression test**,
so the defect cannot come back unnoticed.

This guide is project-agnostic. It extends [Recording-Issues.md](Recording-Issues.md):
everything that guide says about searching, grounding, placement and closure still applies. The
record format is in [`ah-lib/specs/Issue-Files.md`](../specs/Issue-Files.md).

## The lifecycle

| Status        | Means                                                                              | The record carries                                                                            | Leaves this status when                                                                           |
| ------------- | ---------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| `provisional` | Recorded from reading text or code. Not demonstrated.                              | The quotes, each with its document and section; the reasoning; what would demonstrate it      | An adversarial test demonstrates it (→ `open`), or it is closed as invalid, duplicate or wont-fix |
| `open`        | Demonstrated. An adversarial test fails on the current code for the stated reason. | Where the test is, the commit it ran at, the command, the platform and the failing output     | Someone claims the fix (→ `in_progress`)                                                          |
| `in_progress` | A fix is under way.                                                                | A pointer to the branch, plan or claimant, as [Recording-Issues.md](Recording-Issues.md) asks | The fix lands and the test passes (→ closed)                                                      |

An issue that was **measured** rather than read was never provisional. If you ran the software
and quoted what it printed, file it `open` as [Recording-Issues.md](Recording-Issues.md)
describes. It still gets its regression test when it is fixed (§ "Fixing: the regression test").

Only `open` and `in_progress` issues describe demonstrated defects. Other work may link to a
provisional issue. It must not treat one as established: no workaround is built around it, and
it is not counted as a defect in a status report.

Closing is unchanged. It is deleting the record, after the obligation that
[Recording-Issues.md](Recording-Issues.md) § "Rules" attaches to the closure reason. A
provisional issue can also close as a **duplicate**: add its evidence to the existing record
first.

## Writing a provisional issue

Use the record shape of [Recording-Issues.md](Recording-Issues.md), with these additions:

- `:status: provisional`.
- Three more properties, after the four required ones: `:kind:` and `:severity:` from the tables
  below, and `:source:`, which says where the finding came from (the review or campaign and its
  date, or the module that was read).
- `* Observed` holds the quotes. Each names its document and section heading, or its file and
  symbol for code. Give a line number only together with the commit it refers to.
- `* Expected` is what [Recording-Issues.md](Recording-Issues.md) asks for: cite the document
  that decides, or begin with "Not specified. Proposed:".
- `* Evidence` says plainly that the finding was inferred from reading and that nothing was run,
  and names the commits that were read.
- `* Confirmation`, after `* Related`, says what would demonstrate the finding: the repository
  that owns the behaviour, the entry point to drive, the input or sequence that provokes the
  failure, and the output that would show the stated reason. It opens with "Not yet confirmed."
  until the test exists. A sentence that would fit any finding of the same kind is not a plan.

| Kind            | Meaning                                                                                                                            |
| --------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `divergence`    | The implementation behaves differently from what a document states                                                                 |
| `contradiction` | Two statements in the project's documents cannot both hold                                                                         |
| `mistake`       | A claim that is wrong about an operating system, a tool, a protocol or arithmetic, or requirements that cannot all be met together |
| `design`        | A design choice that the reasoning says produces a wrong result, an insecure state or avoidable cost, with a concrete alternative  |
| `gap`           | Behaviour that matters for correctness (a crash, concurrency, an upgrade, a rollback, several users) and that nothing specifies    |
| `stale`         | Normative text that describes a state a later decision or the code has superseded                                                  |

| Severity | Meaning                                                                                                               |
| -------- | --------------------------------------------------------------------------------------------------------------------- |
| `high`   | Would cause incorrect results, a security failure or data loss, or makes the specification unimplementable as written |
| `medium` | Would mislead implementers or users and is likely to produce bugs                                                     |
| `low`    | Real but minor                                                                                                        |

### Check it before you file it

A reviewer produces confident findings that the sources do not support. Before a provisional
issue is filed:

1. **Re-read every quote at the current head of its document.** A quote that is no longer there
   is not evidence.
2. **Search** for an existing record, open or resolved, and for a plan that already covers the
   work ([Recording-Issues.md](Recording-Issues.md) § "Before filing — in this order").
3. **Have a reader who has not seen your reasoning check it.** Give them the claim and its
   citations and nothing else. In an Agent Harbor session that reader is a fresh session or
   sub-agent. If they do not reach the same conclusion from the sources, do not file.
4. **Apply the bar.** File a finding when a competent implementer following the text would build
   something that does not work, when two implementers would build incompatibly, or when a user
   or operator would be harmed. A finding below that bar is fixed directly when you are certain
   and the document is yours to change, and is otherwise left out.

A review that finds nothing has produced a result. Do not fill a quota.

A finding that would change something the developer has stated as a requirement is not an issue.
It is a question for the developer:
[Spec-Driven-Development.md](Spec-Driven-Development.md#authoritative-requirements-vs-design),
rule 6.

## Confirming: the adversarial test

1. **Sync first.** Sync the repository that holds the issue, and the repository the behaviour
   lives in, each to the branch where work lands.
2. **Work from the record.** Whoever writes the test starts from the issue alone. If the
   finder's memory is needed to understand it, the record is incomplete: complete it first.
   Claim the confirmation in the status qualifier, `provisional (confirming: <pointer>)`.
   `in_progress` is for the fix.
3. **Re-read the cited text at the current head.** If the defect has gone, close the issue and
   name the commit that removed it. If only the wording moved, update the quotes.
4. **Search again** for an existing issue, a resolved one, or a plan that covers the work. If
   one exists, merge into it.
5. **Decide what the test is judged against.** For a contradiction, first record which statement
   governs. Use the project's own order of authority where it declares one: a stated requirement
   outranks design, a document the project names as normative outranks a subsystem document, and
   a later dated decision by the owner outranks earlier text. When nothing settles it, the choice
   is the owner's. Record the question in the issue and stop there: an agent does not make this
   decision.
6. **Write the adversarial test.**
   - It encodes the expected behaviour, and is built to provoke the specific failure the issue
     describes: the second user, the crash between two writes, the planted link, the edit that
     keeps the timestamp, the malformed frame.
   - It fails on the current code, and its failure message shows the stated reason. A failure in
     setup or in an unrelated assertion demonstrates nothing.
   - It runs the real code path. Every mock is justified, as
     [Testing-Architecture.md](Testing-Architecture.md) requires.
   - It lives in the repository that owns the behaviour, and is named for the property it
     protects, not for the issue.
   - A defect specific to one platform gets a test on that platform, gated the way the owning
     repository gates platform tests.
   - Until the fix lands the test fails by design, so commit it where it cannot turn the
     project's gate red: as an expected failure where the test framework has one, otherwise on a
     branch the issue names. Never commit it as a skipped test. A skipped test proves nothing in
     either direction.
   - The issue records where the test is. The test names the issue only when the tracker is at
     least as public as the code: a test in a public repository does not cite a private tracker.
7. **Record the confirmation.** Fill in `* Confirmation`: the test's path and repository, the
   commit, the command, the platform, the binary and its version, and the failing output. Then
   set `:status:` to `open`. In an Agent Harbor session, announce it as
   [Confirmed-Issues.md](../skills/agentic-development/Confirmed-Issues.md) describes.
8. **If it cannot be made to fail,** record what was tried, then close the issue as invalid.
   First clarify the document if it could be misread the way the finding read it, so that the
   next review does not file it again.

What counts as an adversarial test depends on the finding:

| Finding                                                             | Adversarial test                                                                                                                                                                                            |
| ------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The code does the wrong thing                                       | An integration or end-to-end test in the owning repository                                                                                                                                                  |
| A document and the code disagree                                    | A test that holds the code to whichever statement governs (step 5)                                                                                                                                          |
| A claim about an operating system, a protocol or a third-party tool | A probe of the real thing at a pinned version that asserts the behaviour the document relies on, kept as a compatibility test                                                                               |
| A security or trust-boundary weakness                               | An attack-shaped test: the hostile actor or input (another user, a planted link, a forged record, an oversized length) succeeds today                                                                       |
| A design weakness                                                   | A test that produces the failure the design permits. If the owner accepts the trade-off, close the issue as wont-fix and record the limit in the owning document. The test may stay as a test of that limit |
| Two documents disagree and nothing implements either yet            | A check over the documents that fails while both statements stand, when a program can detect the disagreement. Otherwise see the next section                                                               |
| Stale or editorial text                                             | No test is possible. See the next section                                                                                                                                                                   |

## Findings with no behaviour behind them

Reading a specification mostly finds defects in the text itself: two statements that cannot both
hold, a statement the project has moved past, a behaviour that nothing specifies. An adversarial
test confirms such a finding only when a program can detect it, for example a constant stated in
two places, a schema and its example, a status vocabulary, or a cross-reference. That check then
stays as a lint.

When no program can detect it, there is nothing to test, and requiring a test stalls the
finding. It is confirmed by the independent reader of § "Check it before you file it", and it is
resolved by a decision and an edit to the document, made by whoever may change that document:

- **File one issue per decision, not one per sentence.** Passages that wait on the same choice
  go in one record that lists each pair of quotes and the answer it proposes. The owner then
  answers once.
- **Say what is being asked.** `* Expected` names the statement proposed to govern and the edit
  that follows from it.
- **It stays `provisional` until the decision is recorded.** The edit is then made, and the
  issue is closed in the commit that makes it. Add a lint where one is cheap.

Stale text that needs no decision, because the code or a dated decision already settles it, is
corrected directly by whoever may change the document. It needs no issue.

## Fixing: the regression test

1. **Fix it where it lives.** Make the fix in the repository that owns the behaviour. Where a
   document must change, change it first or in the same change, never afterwards.
2. **Pass the same test.** The adversarial test passes without any of its assertions weakened.
3. **Prove the test is not vacuous.** With the fix reverted the test fails; with the fix it
   passes. Record both directions once, in the fixing commit's message or in the issue before it
   is deleted.
4. **Keep it as the regression test.** Remove the expected-failure marker or merge the branch,
   and enrol the test in the suite or gate that runs on every change: not skipped, and not
   quarantined. Its header describes the property it protects.
5. **Close the issue.** Name the issue in the fixing commit, and delete the record in that
   commit or in the next one.

An issue that was filed `open` because it was measured follows the same five steps. Its
reproduction becomes the test.

## Keep filing behind confirmation

A provisional issue is cheap to file and expensive to confirm, so a review can outrun
confirmation by orders of magnitude. Unconfirmed findings then bury the tracker's real defects
and nobody can say how many of them are true.

- **Bound the backlog.** Hold a limit on the provisional issues a project has outstanding, and
  confirm or close before filing more. Agent Harbor's issue-hunting campaigns default to ten
  ([Issue-Hunting-Campaigns.md](../../specs/Fleet-Balance/Issue-Hunting-Campaigns.md)).
- **Confirm in order.** `high` first, and among those, security, data loss and silently wrong
  results before the rest.
- **Measure precision.** For each batch, record how many findings were confirmed, how many were
  rejected and why, and how many wait on a decision. A reviewer or a scope whose findings are
  mostly rejected is not worth continuing.
- **Record what was covered.** Note which documents or modules a review read and at which
  commit, including the ones where it found nothing, so that "reviewed and clean" can be told
  from "not reviewed".

## Projects you do not own

The lifecycle applies to a third-party project with two changes:

- **Provisional issues stay in your own tracker.** Upstream receives only confirmed defects,
  filed the way upstream asks, with the adversarial test as the reproduction. Do not send a
  maintainer a finding nobody has demonstrated.
- **The expectation comes from upstream's own text**: its documentation, its reference, or the
  standard it claims to implement. An expectation with no such source is a proposal and is
  offered as one.

Offer the adversarial test to upstream as the regression test, with the fix or ahead of it,
under upstream's contribution rules.

## Trackers without a provisional status

Where issues are files in the repository, `provisional` is a value of `:status:`
([`Issue-Files.md`](../specs/Issue-Files.md) § "The `:status:` vocabulary"). In a hosted
tracker, mark a provisional issue with a label of that name, remove the label when the test
confirms it, and put the test's location in the issue. Close it the way that tracker closes
issues. A project whose own filing guide spells these states differently keeps its spelling: the
states are what matter, and that project's guide wins.

## Provenance

Generalized from the provisional-issue lifecycle Metacraft Labs adopted for the Reprobuild
project, and from its first application to a specification review. Where a project has its own
policy, that policy wins.
