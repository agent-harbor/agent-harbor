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

The guide states the rules. The procedure that applies them to a whole project, as prompts for
the session that runs a review and for the finder, the checker and the confirmer it starts, is
in [`workflows/issue-hunting/`](../workflows/issue-hunting/README.md).

## The lifecycle

| Status        | Means                                                                              | The record carries                                                                            | Leaves this status when                                                                           |
| ------------- | ---------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| `provisional` | Recorded from reading text or code. Not demonstrated.                              | The quotes, each with its document and section; the reasoning; what would demonstrate it      | An adversarial test demonstrates it (→ `open`), or it is closed as invalid, duplicate or wont-fix |
| `open`        | Demonstrated. An adversarial test fails on the current code for the stated reason. | Where the test is, the commit it ran at, the command, the platform and the failing output     | Someone claims the fix (→ `in_progress`)                                                          |
| `in_progress` | A fix is under way.                                                                | A pointer to the branch, plan or claimant, as [Recording-Issues.md](Recording-Issues.md) asks | The fix lands and the test passes (→ closed)                                                      |

A finding passes through three roles. The **finder** reads and files. The **confirmer** writes
the test. The **fixer** makes the test pass. The confirmer works from the record and not from the
finder's reasoning, because that reasoning is what the test has to check: for agents, the
confirmer is a different session from the finder. The confirmer may go on to fix. A session that
has just watched the test fail is well placed to make it pass.

The roles do not need the same capability. Finding a defect by reading, and checking that
finding, are where a stronger reader pays for itself. Confirming is work from a record: build,
write one test, run it. A cheaper agent can do it, either as soon as the issue is filed or in a
later pass over the provisional issues, and what it could not do from the record is the best
measure of how good the record was.

An issue that was **measured** rather than read was never provisional. If you ran the software
and quoted what it printed, file it `open` as [Recording-Issues.md](Recording-Issues.md)
describes. It still gets its regression test when it is fixed (§ "Fixing: the regression test"),
or sooner: a confirmer can write that test from the record ahead of the fix, which then starts
from a failing test. Such a record keeps its measurement under `* Evidence`, and gains a
`* Confirmation` section when its test is written.
This holds claim by claim: when some of the claims in `* Observed` were run and others were
read, the record is `provisional` and says which is which.

Only `open` and `in_progress` issues describe demonstrated defects. An
`open (awaiting decision)` record is counted with the questions instead
(§ "Findings with no behaviour behind them"). Other work may link to a
provisional issue. It must not treat one as established: no workaround is built around it, and
it is not counted as a defect in a status report.

Closing is unchanged. It is deleting the record, after the obligation that
[Recording-Issues.md](Recording-Issues.md) § "Rules" attaches to the closure reason. A
provisional issue can also close as a **duplicate**: add its evidence to the existing record
first.

Adopting this lifecycle does not reclassify the records a project already has. An `open` record
whose evidence was inferred stays `open`, and whoever picks it up writes the test first
(§ "Fixing: the regression test").

## Before a review starts

- **Check that you can file.** An issue is recorded when it is on the mainline branch of the
  repository that holds the project's issues. If you cannot write there, your findings are not
  recorded: put the full text of each in the review's report, and file nothing anywhere else.
- **Check that the archive is there.** The search for resolved issues reads git history
  ([Recording-Issues.md](Recording-Issues.md) § "Searching the archive"). In a shallow clone
  that search comes back empty and looks clean.
- **Check how the project spells the lifecycle.** If its own filing guide shapes the record
  differently, or has no provisional state, settle that before the first finding
  (§ "Trackers and filing guides with their own shape").
- **Check what confirming will need.** Reading needs a checkout. Confirming needs the owning
  repository to build, and one of its existing tests to run, where the confirmer works. It also
  needs somewhere to keep the test: find out whether you may push a branch to the owning
  repository, and ask its owner once if you may not. Settle both before findings queue up
  behind them.
- **Keep a ledger from the first document.** Write down as you go, somewhere that outlives the
  session, what was read and at which commit, and the step each finding has reached. An
  interrupted review is then resumed, not repeated.

## Writing a provisional issue

Use the record shape of [Recording-Issues.md](Recording-Issues.md), with these additions:

- `:status: provisional`.
- Three more properties, after the four required ones: `:kind:` and `:severity:` from the tables
  below, and `:source:`, which says where the finding came from (the review or campaign and its
  date, or the module that was read).
- `* Observed` holds the quotes. Each names its document and section heading, or its file and
  symbol for code. Give a line number only together with the commit it refers to. A statement
  that something is absent, such as "no test covers this", says what was searched.
- `* Expected` is what [Recording-Issues.md](Recording-Issues.md) asks for: cite the document
  that decides, or begin with "Not specified. Proposed:".
- `* Evidence` says plainly that the finding was inferred from reading and that nothing was run,
  and names the commits that were read.
- `* Confirmation`, after `* Related`, says what would demonstrate the finding: the repository
  that owns the behaviour, the entry point to drive, the input or sequence that provokes the
  failure, and the output that would show the stated reason. It has one assertion for each claim
  in `* Observed`. It says where a test of that kind belongs in the repository, whether the
  comparison is exact, and which platforms and variants the test must cover. It opens with "Not
  yet confirmed." until the test exists. A sentence that would fit any finding of the same kind
  is not a plan.

| Kind            | Meaning                                                                                                                            |
| --------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `divergence`    | The implementation behaves differently from what a document, or the code's own documented contract, states                         |
| `contradiction` | Two statements in the project's documents cannot both hold                                                                         |
| `mistake`       | A claim that is wrong about an operating system, a tool, a protocol or arithmetic, or requirements that cannot all be met together |
| `design`        | A design choice that the reasoning says produces a wrong result, an insecure state or avoidable cost, with a concrete alternative  |
| `gap`           | Behaviour that matters for correctness (a crash, concurrency, an upgrade, a rollback, several users) and that nothing specifies    |
| `stale`         | Normative text that describes a state a later decision or the code has superseded                                                  |

When two kinds fit, choose by what has to change: the code (`divergence`), one of two texts
(`contradiction`), a text the project has moved past (`stale`), or text that has yet to be
written (`gap`).

| Severity | Meaning                                                                                                                               |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `high`   | Incorrect results, a security failure or data loss on a path that is in use, or a specification that cannot be implemented as written |
| `medium` | Likely to produce bugs, or to mislead implementers or users. Also a `high` consequence that only an unusual path reaches              |
| `low`    | Real, and nothing in use depends on it today                                                                                          |

Severity follows reach as well as consequence. Ask which callers, gates and users depend on the
behaviour today.

### Check it before you file it

A reviewer produces confident findings that the sources do not support. Before a provisional
issue is filed:

1. **Run it instead, where that is cheap.** If a short probe of the software would settle the
   claim, run the probe. A finding you measured needs no independent reader. After the search
   of step 3 it is filed `open`, with its output.
2. **Re-read every quote at the current head of its document.** A quote that is no longer there
   is not evidence.
3. **Search** for an existing record, open or resolved, and for a plan that already covers the
   work ([Recording-Issues.md](Recording-Issues.md) § "Before filing — in this order"). Look
   also on branches where finished work waits to land, such as a release or stabilisation
   branch: the fix may already be there. For a contradiction, search also for text that
   reconciles the two statements: a plan, a recorded decision, a later section. A finding that
   a plan lists as work still to do is not an issue, measured or not: its evidence goes to the
   plan. A plan that is itself out of date is corrected like any stale text. When it is wrong
   enough to clear the bar, such as a plan that calls shipped work planned while its
   deliverables are missing, it is one finding about the plan, not one for each deliverable.
4. **Have a reader who has not seen your reasoning check it.** In an Agent Harbor session that
   reader is a fresh session or sub-agent. Give the reader the claim in a sentence or two, each
   citation with its document and section (or file and symbol) and the commit it was read at,
   and the bar and the two tables of this guide. Give none of your reasoning. Ask for three
   answers:
   - whether each quote is there as cited;
   - whether anything in the documents, the plans, the tests or the code defeats the claim;
   - whether what remains clears the bar, and what its kind and severity are.

   The reader does not repeat the search of step 3, and does not design the test or the fix.

5. **File what the reader upheld.** Apply the reader's corrections, and say under `* Evidence`
   that the check was made and what it changed. If the reader did not reach the conclusion, or
   what it upheld is below the bar, do not file. If the reader ran the software and its output
   shows the stated reason, the finding has been measured: file it `open` with that command and
   output. The test is then owed by whoever fixes it (§ "Fixing: the regression test").

**The bar.** A finding is worth an issue when a competent implementer following the text would
build something that does not work, when two implementers would build incompatibly, or when a
user or operator would be harmed. The bar is for findings made by reading. A defect you measured
is recorded as [Recording-Issues.md](Recording-Issues.md) says.

A finding below the bar is fixed directly when you are certain and the document is yours to
change. Otherwise it goes on a list of proposed corrections for that document. Keep one list
per document, and offer it to whoever may change the document as a single edit: ten small
corrections are then one review, not ten issues.

Budget for the check. It costs more than the reading that produced the finding, and it earns
that: in the first applications of this guide, every check corrected the record it was given,
by narrowing a trigger, moving a quote to the document it came from, or changing the severity.
No confirmation then overturned a finding that had passed its check.

A review that finds nothing has produced a result. Do not fill a quota.

A finding that would change something the developer has stated as a requirement is not an issue.
It is a question for the developer:
[Spec-Driven-Development.md](Spec-Driven-Development.md#authoritative-requirements-vs-design),
rule 6.

## Confirming: the adversarial test

1. **Sync first.** Sync the repository that holds the issue, and the repository the behaviour
   lives in, each to the branch the project lands work on. That branch may not be the default
   one.
2. **Work from the record.** Whoever writes the test starts from the issue, and from what the
   repositories document about themselves: how to build, and how to run one test. If the
   finder's memory is needed to understand the issue, the record is incomplete: complete it
   first.
3. **Claim it where someone else could pick it up.** The claim goes in the status qualifier with
   the date and time it was made: `provisional (confirming: <pointer>, <date>)`. `in_progress`
   is for the fix. Remove the claim when you stop, finished or not. A claim with no work behind
   its pointer may be released by anyone, who says so in the commit that releases it.
4. **Re-read the cited text at the current head.** If the defect has gone, close the issue and
   name the commit that removed it. If only the wording moved, update the quotes. If the text
   was corrected and the behaviour it described is unchanged, the finding is no longer the one
   that was filed: rewrite the record against the new text, or close it when the new text
   makes the behaviour correct.
5. **Search again** for an existing issue, a resolved one, or a plan that covers the work. If
   one exists, merge into it.
6. **Decide what the test is judged against.** Most findings do not need a decision before
   their test can be written. Stop for one only in two cases: no statement can be named that
   the behaviour would violate, and the record proposes none; or two statements conflict on
   exactly the behaviour the test would assert. An expectation that is only proposed is not a
   reason to stop, and neither is a remedy that is still undecided. Judge the record part by
   part: one claim may wait on a decision while another can be tested today.
   - **Two statements conflict.** Record which one governs. Use the project's own order of
     authority where it declares one: a stated requirement outranks design, a document the
     project names as normative outranks a subsystem document, a document's own rule of
     precedence governs the statements it covers, and a later decision by the owner outranks
     earlier text. A decision counts when it is recorded as one, with its date and who made
     it. The order in which unmarked text was committed decides nothing, and neither does the
     name on a commit. When nothing settles it, the choice is the owner's. Record the question
     as § "Findings with no behaviour behind them" describes and stop there: an agent does not
     make this decision.
   - **The expectation is a proposal** ("Not specified. Proposed:"). The test encodes the
     proposal and says so in its header. It shows what the software does today. Whether that
     is a defect is still the owner's to say: once the test fails, the record is
     `open (awaiting decision)`, `* Expected` keeps "Not specified. Proposed:", and the fix
     begins with the owner accepting the expectation.
7. **Write the adversarial test.**
   - It encodes the expected behaviour, and is built to provoke the specific failure the issue
     describes: the second user, the crash between two writes, the planted link, the edit that
     keeps the timestamp, the malformed frame.
   - It has an assertion for each claim in `* Observed` that a program can check.
   - It fails on the current code, and its failure message shows the stated reason. A failure in
     setup or in an unrelated assertion demonstrates nothing.
   - It carries a control: the same setup driven in a way that works today, which passes. The
     control shows that the failure is the defect and not the fixture.
   - It can pass. A test that would be skipped once the defect is fixed, or that no fix could
     satisfy, is not a regression test.
   - It runs the real code path. Every mock is justified, as
     [Testing-Architecture.md](Testing-Architecture.md) requires.
   - It lives in the repository that owns the behaviour, and is named for the property it
     protects, not for the issue. It passes that repository's own format and lint checks.
   - A defect specific to one platform gets a test on that platform, gated the way the owning
     repository gates platform tests.
   - Commit it as soon as it has failed once for the stated reason, and tidy it afterwards. An
     interrupted session then loses nothing. § "Where the failing test lives" says where that
     commit goes.
8. **Record the confirmation.** Fill in `* Confirmation`: the test's path and repository, the
   commit it ran at, the commits of any sibling repositories it was built against, the command,
   the platform, the binary and its version, the failing output, and what the test does not
   cover. Correct the rest of the record where the test showed it to
   be wrong: a narrower trigger, a different expected value, a claim that did not hold. When the
   test demonstrates some of the record's claims and the others still wait, split the record:
   the demonstrated part becomes `open`, and the rest stays provisional in a record of its own.
   Anything else you measured on the way that bears on the fix goes under `* Evidence`, dated.
   Then set
   `:status:` to `open` (`open (awaiting decision)` when the expectation is a proposal,
   step 6), or to `in_progress` if you are going on to fix it. In an Agent Harbor
   session, announce it as
   [Confirmed-Issues.md](../skills/agentic-development/Confirmed-Issues.md) describes.
9. **If the behaviour turns out to be correct,** record what was tried, then close the issue as
   invalid. First clarify the document if it could be misread the way the finding read it, so
   that the next review does not file it again.
10. **If the test could not be built or run,** the finding is neither confirmed nor refuted.
    Leave it `provisional`, record under `* Confirmation` what stopped the run (the build, a
    platform, access), and release the claim. A test that ran on a substitute for the
    repository's own build, such as the same compiler version obtained another way, counts as
    run: the record names the substitute, and whoever lands the fix reruns the test the
    repository's own way.

What counts as an adversarial test depends on the finding:

| Finding                                                             | Adversarial test                                                                                                                                                                                            |
| ------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The code does the wrong thing                                       | An integration or end-to-end test in the owning repository                                                                                                                                                  |
| A document and the code disagree                                    | A test that holds the code to whichever statement governs (step 6)                                                                                                                                          |
| A claim about an operating system, a protocol or a third-party tool | A probe of the real thing at a pinned version that asserts the behaviour the document relies on, kept as a compatibility test                                                                               |
| A security or trust-boundary weakness                               | An attack-shaped test: the hostile actor or input (another user, a planted link, a forged record, an oversized length) succeeds today                                                                       |
| A design weakness                                                   | A test that produces the failure the design permits. If the owner accepts the trade-off, close the issue as wont-fix and record the limit in the owning document. The test may stay as a test of that limit |
| Two documents disagree and nothing implements either yet            | A check over the documents that fails while both statements stand, when a program can detect the disagreement. Otherwise see § "Findings with no behaviour behind them"                                     |
| Stale or editorial text                                             | No test is possible. See § "Findings with no behaviour behind them"                                                                                                                                         |

### Where the failing test lives

Until the fix lands the test fails by design. It must not turn the project's gate red, and it
must not be lost. In order of preference:

1. **In the suite, as an expected failure,** where the test framework has a marker that keeps
   the assertion and reports an unexpected pass. A marker that inverts the assertion, or one
   that skips the test, is not such a marker. Never commit the test as skipped: a skipped test
   proves nothing in either direction.
2. **On a branch of the owning repository** that holds the test and nothing else, one commit on
   top of the landing branch, under a name that says what it is, such as
   `provisional/<property>`. The issue names the branch and the commit.
3. **As a patch in the issue,** when you cannot write to the owning repository: a project you do
   not own, or code you may read and not push to. `* Confirmation` then carries the patch, the
   commit it applies to, the command and the failing output.

The issue records where the test is. The test names the issue only when the tracker is at least
as public as the code. A test in a public repository does not cite a private tracker, and
neither does its branch name or its commit message. Check the repository's visibility yourself
before the first push. Do not take it from a list someone else wrote.

A test that demonstrates a security weakness is an exploit until the fix ships. It does not go
to a repository the public can read, whatever the order above says: it stays as a patch in a
tracker that is private, and the project's disclosure policy decides the rest.

The run is recorded at the commit it happened at. If the landing branch has moved since and a
re-run is expensive, say so, and say whether the code under test is unchanged at the new head.
The fix begins by running the test again (§ "Fixing: the regression test").

## Findings with no behaviour behind them

Reading a specification mostly finds defects in the text itself: two statements that cannot both
hold, a statement the project has moved past, a behaviour that nothing specifies. An adversarial
test confirms such a finding only when a program can detect it, for example a constant stated in
two places, a schema and its example, a status vocabulary, or a cross-reference. That check then
stays as a lint. It fails while both statements stand and passes under either resolution. A
check that encodes one side has made the owner's decision for them.

When no program can detect it, there is nothing to test, and requiring a test stalls the
finding. It is confirmed by the independent reader of § "Check it before you file it", and it is
resolved by a decision and an edit to the document, made by whoever may change that document.
The same holds for a finding about behaviour whose test cannot be written until someone chooses
which statement governs (§ "Confirming: the adversarial test", step 6).

- **Mark it.** The status reads `provisional (awaiting decision)`. Nobody then tries to write a
  test for it, and it is counted with the questions and not with the findings that wait for a
  test.
- **Say what stands in for the test.** `* Confirmation` names the independent check that upheld
  the finding. Where a program could detect the defect, it describes that check. Otherwise it
  says that none can.
- **File one issue per decision, not one per sentence.** Passages that wait on the same choice
  go in one record that lists each pair of quotes and the answer it proposes. The owner then
  answers once.
- **Ask a question that can be answered.** The record states the question, the answers it could
  have with the statements that support each, why the project's order of authority does not
  settle it, and what each answer would change in the documents, the code and the plans. Put
  that under a heading of its own, `* Decision needed`, after `* Confirmation`, so that every
  open question in a tracker can be listed with one search. `* Expected` names the answer the
  reviewer proposes.
- **Close it with the decision.** Once the decision is recorded, the edit is made and the issue
  is closed in the commit that makes it. Where the decision makes the code wrong, the record
  continues as an ordinary provisional issue with a test to write. Add a lint where one is
  cheap.

A defect that has been demonstrated is `open` even when its fix needs a choice only the owner
can make. Its qualifier says so in the same words, `open (awaiting decision)`, and `* Expected`
lists the choices. It is counted with the questions too. A fix session does not take it until
the decision is recorded.

Stale text that needs no decision, because the code or a dated decision already settles it, is
corrected directly by whoever may change the document. It needs no issue.

## Fixing: the regression test

1. **See it fail first.** Bring the adversarial test onto the head you are fixing, from its
   branch or from the patch in the issue, and run it. If it passes there, the defect has gone:
   keep the test, close the issue and name the commit that removed the defect.
2. **Fix it where it lives.** Make the fix in the repository that owns the behaviour. Where a
   document must change, change it first or in the same change, never afterwards.
3. **Pass the same test.** The adversarial test passes without any of its assertions weakened.
4. **Prove the test is not vacuous.** With the fix reverted the test fails; with the fix it
   passes. Record both directions once, in the fixing commit's message or in the issue before it
   is deleted.
5. **Keep it as the regression test.** The test lands with the fix: remove the expected-failure
   marker, or bring in the branch's commit and delete the branch. Enrol the test in the suite or
   gate that runs on every change: not skipped, and not quarantined. Its header describes the
   property it protects.
6. **Close the issue.** Name the issue in the fixing commit, and delete the record in that
   commit or in the next one.

An issue that was filed `open` because it was measured follows the same steps. Its reproduction
becomes the test.

## Keep filing behind confirmation

A provisional issue is cheap to file and expensive to confirm, so a review can outrun
confirmation by orders of magnitude. Unconfirmed findings then bury the tracker's real defects
and nobody can say how many of them are true.

- **Bound the re-review.** Count the provisional issues waiting for a test per reviewed scope:
  the documents or modules one review read. While a scope holds the limit, do not review it
  again; confirm or close its issues first, so that a scope is not reviewed again while its
  earlier findings are still being addressed. The limit does not hold back filing: every
  finding that passes its check is filed. Agent Harbor's issue-hunting campaigns default to ten
  per scope unit ([Issue-Hunting-Campaigns.md](../../specs/Fleet-Balance/Issue-Hunting-Campaigns.md)).
- **Bound the questions more tightly.** Issues that await a decision wait on one person. Hold a
  smaller limit on those, provisional and open together, and stop looking for more while it is
  reached.
- **Bound the check.** A check is of one claim. Left unbounded, a strong reader turns it into a
  second review, and the checks then cost far more than the reading that produced the
  findings.
- **Confirm in order.** `high` first, and among those, security, data loss and silently wrong
  results before the rest.
- **Give each checker and each confirmer its own working copy.** Two tests being written in one
  checkout collide, and a checker that can read the finder's notes or another checker's answer
  is no longer independent.
- **Measure precision.** For each batch, record how many findings were confirmed, how many were
  rejected and why, and how many wait on a decision. A reviewer or a scope whose findings are
  mostly rejected is not worth continuing.
- **Record what was covered.** The ledger notes which documents or modules a review read and at
  which commit, including the ones where it found nothing, so that "reviewed and clean" can be
  told from "not reviewed".

## Projects you do not own

The lifecycle applies to a third-party project with two changes:

- **Provisional issues stay in your own tracker.** Upstream receives only confirmed defects,
  filed the way upstream asks, with the adversarial test as the reproduction. Do not send a
  maintainer a finding nobody has demonstrated.
- **The expectation comes from upstream's own text**: its documentation, its reference, or the
  standard it claims to implement. An expectation with no such source is a proposal and is
  offered as one.

You cannot push to upstream's repository, so the test travels as a patch
(§ "Where the failing test lives"). Offer it to upstream as the regression test, with the fix
or ahead of it, under upstream's contribution rules.

## Trackers and filing guides with their own shape

Where issues are files in the repository, `provisional` is a value of `:status:`
([`Issue-Files.md`](../specs/Issue-Files.md) § "The `:status:` vocabulary"). A project whose own
filing guide shapes the record differently keeps its shape and its spellings, and that guide
wins. What the lifecycle needs from any record is small:

| The lifecycle needs               | In an Issue-Files record            | In any other record                                |
| --------------------------------- | ----------------------------------- | -------------------------------------------------- |
| The state                         | `:status: provisional`, then `open` | The record's status field, or a label              |
| Kind, severity and source         | `:kind:`, `:severity:`, `:source:`  | Three fields with those names                      |
| The plan for the test, then proof | `* Confirmation`, after `* Related` | A section with that name, at the end of the record |

In a hosted tracker, mark a provisional issue with a label of that name, remove the label when
the test confirms it, and put the test's location in the issue. Close it the way that tracker
closes issues.

A filing guide whose status vocabulary is closed and has no such state cannot hold a provisional
issue. Do not stretch another of its states to cover one. Propose the addition to whoever owns
the guide. Until it is adopted, the findings stay in the review's report.

## Provenance

Generalized from the provisional-issue lifecycle Metacraft Labs adopted for the Reprobuild
project, and from its first application to a specification review. Revised after the lifecycle
was applied to further projects of different kinds, where sessions that had not seen it before
hunted, checked, filed and confirmed under it and reported where it failed them. Where a
project has its own policy, that policy wins.
