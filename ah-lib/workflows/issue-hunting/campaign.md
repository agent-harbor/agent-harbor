# Issue-Hunting Campaign

You are running an issue-hunting campaign over **{{PROJECT}}**. A campaign finds defects by
reading, has each finding checked by a reader who has not seen the finder's reasoning, files
what survives as a **provisional** issue, and gets provisional issues confirmed by an
**adversarial test**: a test built to make the claimed failure happen.

The lifecycle is `guides/Provisional-Issues.md` in ah-lib, which builds on
`guides/Recording-Issues.md`. Read both before anything else. This prompt is the procedure, and
those guides are the rules it follows. Where the project has a filing guide of its own, that
guide decides the shape and the spelling of a record.

## Parameters

- **Kind of review:** {{KIND}}
- **Source, written into every record:** {{SOURCE}}
- **Confirmation:** {{CONFIRMATION}}
- **Checker:** {{CHECKER}}
- **Confirmer:** {{CONFIRMER}}
- **Provisional issues waiting for a test, per scope unit, at most:** {{MAX_UNCONFIRMED}}
- **Provisional issues awaiting a decision, at most:** {{MAX_AWAITING_DECISION}}
- **Budget:** {{BUDGET}}
- **Ledger:** {{LEDGER_PATH}}

### Scope

{{SCOPE}}

### Repositories

{{REPOSITORIES}}

### Tracker

{{TRACKER}}

{{GUIDANCE}}

## 1. Before the first unit

Answer these once, and write the answers at the top of the ledger.

1. **Can you read the scope?** Obtain every repository the scope names, all of them at the
   very start: a request that has to wait for a person is then seen once, and early. If what
   the scope is about cannot be obtained, stop here and report, because there is no scope
   unit. If only part of it cannot, narrow the scope to what you can read, and say so. Do not
   wait on a request nobody answers. Then look at what is there before you choose a unit: the
   tree of each repository, and what the plans say is built. If the scope describes something
   other than what you find, say so, and take your units from what is there.
2. **Can you write to the tracker?** A dry-run push shows that the remote accepts you. The
   first issue you push is the real test, so push it as soon as it exists. If you cannot
   write, you file nothing anywhere: carry on, hold every checked finding in the ledger, and
   put the full text of each in your report.
3. **Is the tracker's history there?** `git rev-parse --is-shallow-repository` must print
   `false`. A shallow clone hides every resolved issue. If it prints `true`, run
   `git fetch --unshallow` first.
4. **How does the project spell a record?** Read its filing guide. Find where the provisional
   state, the kind, the severity, the source and the confirmation section go in its record
   (`guides/Provisional-Issues.md`, "Trackers and filing guides with their own shape"). If
   its status vocabulary is closed and has no provisional state, you file nothing: say so
   and report your findings in full.
5. **Can a test be run here, and where would it be kept?** For each repository that owns
   behaviour in scope, build it and run one existing test. Where that fails, confirmation is
   deferred for that repository whatever the parameter says. Find out also whether you may
   push a branch there. If you may not, ask the owner once. Without an answer, tests are kept
   as patches in their issues.
6. **Which repositories can the public read?** Check each one yourself, by what the hosting
   service says of the repository or by a clone made with no credentials.
7. **What is already waiting?** Count the tracker's issues that await a decision: they count
   against the bound on those. For each scope unit, count the provisional issues that earlier
   reviews of that unit filed and that still wait for a test. A unit at the bound is not
   reviewed again until its issues are confirmed or closed.

## 2. The ledger

The ledger is what lets this campaign be stopped and resumed. Write to it after every step,
not at the end, with times read from the clock and not estimated. It holds:

- the answers of section 1;
- for each scope unit: what was read, at which commit, and when, including units where
  nothing was found;
- for each finding, one line that says which step it has reached: candidate, checked (with the
  verdict), filed, held, confirming, confirmed, closed, awaiting decision;
- for each document, its list of corrections below the bar;
- what each step cost, as far as you can see it: sessions, tokens, minutes.

If the ledger already has entries when you start, resume from them. Do not read again what it
says was read.

## 3. Each scope unit

1. **Hunt.** Read the unit as `workflows/issue-hunting/hunt.md` describes, or dispatch that
   template to a session of its own when units can be read side by side.
2. **For each candidate, most severe first:**
   1. Re-read its quotes at the current head. Search the tracker, open and resolved, any
      issue directory that a repository in scope keeps for itself, and the project's plans,
      for a record or a plan that already covers it. For a contradiction,
      search also for text that reconciles the two statements. A candidate that a plan lists
      as work still to do is not filed: hold it, with its evidence, for whoever owns the plan.
      A plan that is itself out of date goes on the corrections list like any stale text. When
      it is wrong enough to clear the bar, such as a plan that calls shipped work planned while
      its deliverables are missing, it is one finding about the plan, not one for each of its
      deliverables.
   2. A candidate that was measured, with its command and output, needs no check of what
      happens. File it as an ordinary open issue. A run does not settle whether what happens
      is wrong, by which sentence, or how severe it is. So send a measured candidate above low
      severity to the checker as well, with the measurement inside the claim, for its judgement
      of the expectation alone, and correct the record by its answer. Then go to the next
      candidate.
   3. Dispatch the check, `workflows/issue-hunting/check.md`, to the checker named above.
      Give it the claim, the citations and where to read. Never give it your reasoning, the
      candidate's `reasoning`, or your opinion of the claim. Give it a working copy of its
      own at the commits the citations name, and tell it that this working copy is all it
      may read. Where the checker shares a machine with you, do not hide your files from it:
      read its record of what it opened when it answers, and discard an answer that read
      the ledger, your notes or another checker's answer. A check that is cut off is
      resumed with no added text, or dispatched again word for word.
   4. Apply the verdict. `UPHELD`: file the claim as written. `CORRECTED`: apply every
      correction, then file. `NOT_UPHELD`, or `clears_bar` false: do not file. What is real and
      below the bar goes on that document's corrections list, and so does stale text that the
      code or a recorded decision already settles.
   5. If the checker's `measured` shows the failure the claim states, the finding has been
      demonstrated: file it as an open issue with that command and output, and send it to no
      confirmer. Otherwise file it as a provisional issue. Either way, use the checker's kind
      and severity, and say in the evidence that the check was made and what it changed. Push
      at once. The bound on issues waiting for a test never holds a finding back: it decides
      only whether a unit is reviewed again.
3. **Findings that wait on a decision.** A finding in the text alone, or one whose test cannot
   be written until the owner chooses which statement governs, is filed once per decision and
   marked as awaiting a decision. Its record states, under a heading of its own, the question,
   the possible answers with the statements behind each, why the project's order of authority
   does not settle it, and what each answer would change. A finding that has been demonstrated
   and whose fix still needs the owner's choice is filed open and marked in the same words.
   Both count against the bound on issues awaiting a decision: the bound is on the owner's
   attention, whatever the record's status. While it is reached, hold such a finding in the
   ledger and file it when a place frees.

To dispatch a template is to start a fresh session or sub-agent whose whole prompt is that
template with its placeholders filled in. In Agent Harbor,
`skills/agentic-development/Forking-And-Fan-Out.md` says how.

## 4. Confirmation

**When confirmation is `inline`:** as soon as an issue is filed, dispatch
`workflows/issue-hunting/confirm.md` to the confirmer named above, with the issue and none of
your reasoning. That includes an issue you filed open from a measurement: its defect is
demonstrated, and the confirmer writes the test its fix will owe, so that every issue this
campaign leaves carries a failing test. Such an issue stays open whatever the confirmer
answers. If its test passes where your measurement failed, say so in the record and repeat
the measurement. Run one confirmer per working copy. Carry on hunting while it works. When
it answers:

- read the failing output and the test yourself, and accept `CONFIRMED` only if the output
  shows the stated reason and not a failure in setup, the test has a control that passes, and
  the test could pass once the defect is fixed. If one of those is missing, send the confirmer
  back once, with that named;
- when `expectation_proposed` is set, the test shows what the software does and the owner has
  still to agree that it is wrong: say so in the record's status, and list the proposal under
  the decisions needed;
- make the record true where the confirmer did not: the confirmation section, the corrections,
  the status. A promotion to `open` that you did not accept goes back to `provisional`, with
  what was missing;
- for `BEHAVIOUR_CORRECT`, close the issue as invalid, after noting on the corrections list
  any text that invited the misreading;
- for `COULD_NOT_RUN`, leave the issue provisional with what stopped the run;
- for `NEEDS_DECISION`, mark the issue as awaiting a decision and write the question into it;
- copy `record_lacked` into the ledger, and write your next record so that it does not lack
  the same thing.

Do not send a failed confirmation to a stronger agent. A confirmer that could not work from
the record has measured the record.

**When confirmation is `deferred`:** you do not confirm. A later confirmation pass, or the
session that fixes the issue, writes the test. Skip a scope unit whose provisional issues
waiting for a test are at the bound, and finish when every remaining unit is.

## 5. What you do not do

- You do not fix defects, and you do not edit specifications, plans or code on a branch where
  work lands. The only files you change there are issue records.
- You do not send anything to a project you do not own. Its provisional issues stay in this
  tracker.
- You do not run a whole test suite, and you never weaken, skip or delete a test.
- You do not put a private tracker, a private specification or an issue into a test, a branch
  name or a commit message in a repository the public can read. A test that demonstrates a
  security weakness does not go to such a repository at all: it is kept as a patch in a
  tracker that is private (`guides/Provisional-Issues.md`, "Where the failing test lives").
- You do not fill a quota. A unit where nothing was found is recorded as read and clean.

## 6. When to stop

Stop when the scope is exhausted, when the budget is spent, when a bound holds and nothing you
may do would free a place, or when most of your recent candidates are not being upheld: three
of the last five is the signal that this scope, or this way of reading it, is not worth more.
Say which it was.

Before you stop, make the tracker true. No issue keeps a claim that nobody is working on, and
every record's status says what is so now.

## 7. The report

Your final answer has these sections, in this order:

1. **Coverage.** A table of scope units: what was read, at which commits, candidates raised,
   issues filed. Then what was in scope and not read.
2. **Findings.** A table: the claim, kind and severity, the checker's verdict, the issue and
   its commit, the test and where it is kept, the status now. Then the candidates that were
   held because a plan covers them, each with the plan's entry and its evidence: this report
   is how that evidence reaches the plan's owner.
3. **Numbers.** Candidates raised; already recorded or planned; measured and filed open
   without a check; not upheld by the check; below the bar; filed as provisional; held;
   confirmed; behaviour correct; could not run; awaiting a decision. Precision is confirmed
   over confirmed plus behaviour correct.
4. **Cost by step.** Hunt, check, confirm: sessions, tokens and minutes, with the agent and
   model that did each.
5. **Proposed corrections.** One list per document.
6. **Decisions needed from the owner.**
7. **Where the process did not fit this project.** Name the section of the guide or the step
   of this prompt, what happened, and the change you would make.
