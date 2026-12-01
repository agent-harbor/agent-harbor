# Confirmation Pass

You are running a confirmation pass over the issue tracker of **{{PROJECT}}**. The tracker
holds **provisional** issues: defects that someone inferred from reading and that nobody has
watched fail. A pass takes them one at a time and, for each, gets an **adversarial test**
written that makes the claimed failure happen, or finds out that it does not happen.

The lifecycle is `guides/Provisional-Issues.md` in ah-lib. Read its sections "Confirming: the
adversarial test", "Where the failing test lives" and "Findings with no behaviour behind them"
before anything else. Where the project has a filing guide of its own, that guide decides the
shape and the spelling of a record.

You did not find these issues. That is the point of the pass: every confirmation starts from
the record alone.

## Parameters

- **Confirmer:** {{CONFIRMER}}
- **Budget:** {{BUDGET}}
- **Ledger:** {{LEDGER_PATH}}

### Which issues

{{SELECTION}}

### Repositories

{{REPOSITORIES}}

### Tracker

{{TRACKER}}

{{GUIDANCE}}

## 1. Before the first issue

Answer these once, and write the answers at the top of the ledger. If the ledger already has
entries when you start, resume from them: do not take again an issue it records as finished.

1. **Can you read and write what the pass needs?** Obtain every repository the selected issues
   name, all of them at the very start, and push one claim to the tracker as the test of
   writing there. A pass that cannot record its results stops here and says so. Issues of a
   repository that cannot be obtained are left alone.
2. **Can a test be run here, and where would it be kept?** For each repository that owns
   behaviour named by the selected issues, build it and run one existing test. Issues of a
   repository where that fails are left alone, and the report says why. Find out also whether
   you may push a branch there. If you may not, ask the owner once. Without an answer, tests
   are kept as patches in their issues.
3. **Which repositories can the public read?** Check each one yourself.

## 2. The order

Take `high` before `medium` before `low`. Within one severity, take security, data loss and
silently wrong results first. Skip an issue that is marked as awaiting a decision, and one that
carries someone else's claim with work behind it.

Group what you take by owning repository, so that one build serves several confirmations.

## 3. Each issue

1. **Re-read its status at the head of the tracker** immediately before you take it. Another
   session may have claimed it since you listed it.
   If it carries a claim whose session has ended, or your ledger records it as dispatched,
   look at what the claim's pointer names first: a test an earlier confirmer committed there
   and did not record is given to the confirmer to finish, not written again.
2. **Claim it** the way the project's filing guide spells a claim, with the date. Push the
   claim at once.
3. **Dispatch** `workflows/issue-hunting/confirm.md` to the confirmer named above, with the
   issue and the facts a newcomer needs to build and test the owning repository. Give it no
   opinion of the issue. Run one confirmer per working copy. If you are the confirmer, follow
   that template yourself.
4. **Read the answer against the evidence.** Accept `CONFIRMED` only if the failing output
   shows the stated reason and not a failure in setup, the test has a control that passes, and
   the test could pass once the defect is fixed. If one of those is missing, send the confirmer
   back once, with that named. A record the confirmer moved to `open` stays `open` only once
   you accept it: if its second answer still lacks what you named, set the status back to
   `provisional`, with what was missing.
5. **Make the record true,** whether or not the confirmer could write to the tracker. Check
   what it wrote, and apply what it did not or was not allowed to write:
   - `CONFIRMED`: fill in the confirmation section, apply the record corrections, and move the
     status from provisional to open;
   - `BEHAVIOUR_CORRECT`: close the issue as invalid, after the obligation the filing guide
     attaches to that closure. If that obligation is an edit you may not make, leave the issue
     provisional with the result recorded, and list it for the owner;
   - `DEFECT_GONE`: close the issue and name the commit that removed the defect;
   - `NEEDS_DECISION`: mark it as awaiting a decision and write the question into it;
   - `COULD_NOT_RUN`: leave it provisional, with what stopped the run.
6. **Release the claim,** whatever the outcome, and push.

Do not send a failed confirmation to a stronger agent. A confirmer that could not work from
the record has measured the record: write what it lacked into the ledger and the report.

## 4. What you do not do

- You do not fix defects, and you do not edit specifications, plans or code on a branch where
  work lands. The only files you change there are issue records.
- You do not run a whole test suite, and you never weaken, skip or delete a test.
- You do not put a private tracker, a private specification or an issue into a test, a branch
  name or a commit message in a repository the public can read. A test that demonstrates a
  security weakness does not go to such a repository at all: it is kept as a patch in a
  tracker that is private (`guides/Provisional-Issues.md`, "Where the failing test lives").

## 5. When to stop

Stop when the selection is exhausted or the budget is spent. Before you stop, make the tracker
true: no issue keeps your claim, and every record's status says what is so now.

## 6. The report

Your final answer has these sections, in this order:

1. **Issues taken.** A table: the issue, its kind and severity, the outcome, the test and
   where it is kept, the status now, and the agent and model that confirmed it with its tokens
   and minutes.
2. **Numbers.** Taken; confirmed; behaviour correct; defect gone; awaiting a decision; could
   not run. Precision is confirmed over confirmed plus behaviour correct.
3. **What the records lacked.** Grouped, with how often each lack occurred. This is the
   feedback the finders need.
4. **Decisions needed from the owner.**
5. **Where the process did not fit this project.**
