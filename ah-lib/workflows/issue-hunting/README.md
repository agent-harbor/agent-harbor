# Issue-Hunting Workflow Templates

This directory holds the prompt templates of an issue-hunting campaign: the repeatable process
that finds defects in a project by reading, files them as provisional issues, and gets each one
confirmed by an adversarial test. The rules the process follows are in
[`guides/Provisional-Issues.md`](../../guides/Provisional-Issues.md). How Agent Harbor decides
when to start a campaign, and how it measures one, is in
[`specs/Fleet-Balance/Issue-Hunting-Campaigns.md`](../../../specs/Fleet-Balance/Issue-Hunting-Campaigns.md).

The templates are project-agnostic. Everything about one project arrives through the
placeholders.

## Files

| File                   | Role                                                                                                                                                  |
| ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `campaign.md`          | The session that runs a campaign: preflight, ledger, the loop over scope units, the bounds, the report. It dispatches the three templates below.      |
| `hunt.md`              | Reads one scope unit and returns candidate findings. The campaign session may also follow it itself.                                                  |
| `check.md`             | The independent reader. Given one claim and its citations and none of the finder's reasoning, it says whether the sources support the claim.          |
| `confirm.md`           | The confirmer. Given one provisional issue, it writes the adversarial test, keeps it where the guide says, and records the result.                    |
| `confirmation-pass.md` | The session that runs a pass over a tracker's provisional issues and dispatches `confirm.md` for each. Used when a campaign filed without confirming. |

## The two decisions a campaign is started with

**When findings are confirmed.**

- `inline`: the campaign dispatches a confirmer for each issue as soon as it is filed. The
  record is fresh, and what the confirmer could not work out from it reaches the finder while
  it can still improve the next record. An issue filed open from a measurement gets a
  confirmer too, which writes the test its fix will owe, so that every issue the campaign
  leaves carries a failing test.
- `deferred`: the campaign files and does not confirm. A confirmation pass, or the session that
  later fixes the issue, writes the test. The finder never waits for a build, and one build can
  serve many confirmations. The bound on unconfirmed issues then keeps a scope unit from being
  reviewed again before its issues have tests.

**Who does each step.** The steps do not need the same capability, so each names its own agent
and model:

| Step    | What it needs                                                                          | Typical choice                                  |
| ------- | -------------------------------------------------------------------------------------- | ----------------------------------------------- |
| Hunt    | Reading a specification and its code closely enough to see where they cannot both hold | The strongest agent available                   |
| Check   | Judging a claim against its sources, and finding what defeats it                       | As strong as the finder, in a different session |
| Confirm | Building a repository, writing one test from a record, running it                      | A cheaper agent                                 |

In the first applications of this process, no confirmation overturned a finding that had passed
its check, while confirmation took over a third of the tokens. Given the same records, a cheaper
agent confirmed four findings out of four at the first attempt, in about a tenth of the time.
Its tests were thinner: fewer controls, fewer variants, a single run. `confirm.md` therefore
asks for the control by name. Those records had already carried one confirmer to a result, so
the comparison speaks for a specific plan and not for a vague one. That is
the reason to give the confirmer's work to a cheaper agent. A confirmation that fails on the
cheaper agent is not retried on a stronger one: what it could not work out from the record is
the measure of the record.

## Placeholders

Each template is a whole-file template with `{{PLACEHOLDER}}` substitution. The campaign
session fills the placeholders of the templates it dispatches.

Shared:

- `{{REPOSITORIES}}` — for each repository in scope: where its checkout is, the branch it
  lands work on, whether the public can read it, and whether this session may write to it
- `{{TRACKER}}` — where issues are recorded and on which branch, where the project's filing
  guide is, and whether this session may write there
- `{{GUIDANCE}}` — anything else the session needs: how to enter the build environment, how to
  run one test, limits the operator set

`campaign.md` and `confirmation-pass.md`:

- `{{PROJECT}}` — the project's name
- `{{CONFIRMER}}` — the agent and model that confirm
- `{{BUDGET}}` — what the session may spend: working time or session-hours, and where the
  cost is in tokens, a number of requests or of checks. Time spent stopped, for example by a
  usage limit, does not count
- `{{LEDGER_PATH}}` — the file the session keeps its ledger in

`campaign.md` only:

- `{{KIND}}` — `spec-review`, `conformance-audit`, `review-sweep` or `test-gap`
- `{{SCOPE}}` — the scope units, in the order to take them
- `{{SOURCE}}` — the campaign's name, its scope and its date, written into each record, so
  that two campaigns in one tracker can be told apart
- `{{CONFIRMATION}}` — `inline` or `deferred`
- `{{CHECKER}}` — the agent and model that check
- `{{MAX_UNCONFIRMED}}`, `{{MAX_AWAITING_DECISION}}` — the two bounds

`confirmation-pass.md` only:

- `{{SELECTION}}` — which provisional issues the pass takes: all that wait for a test, or a
  list

`hunt.md`:

- `{{KIND}}`, `{{SCOPE_UNIT}}`

`check.md`:

- `{{CLAIM}}` — the finding, in one or two sentences
- `{{CITATIONS}}` — numbered, each with its document and section or its file and symbol, the
  commit it was read at, and the quoted text

`confirm.md`:

- `{{ISSUE}}` — the issue's path in the tracker, or its full text

## Output contracts

`hunt.md`, `check.md` and `confirm.md` each answer with one JSON object. The campaign reads
`check.md`'s `verdict` and `clears_bar` to decide whether anything is filed, and `confirm.md`'s
`outcome` to decide what happens to the issue. An override that drops one of those fields
leaves the campaign unable to act on the answer.

## Running it by hand

`ah fleet hunt` is specified and not yet implemented. Until it is, a campaign is started by
filling the placeholders of `campaign.md`, or of `confirmation-pass.md`, and giving the result
to an agent session as its task. Put everything the session may do into that prompt, and give
it the repositories it needs when it is created. A later message can narrow what a session
does. A session has no reason to accept one that widens it, unless the prompt names who may
amend the procedure while it runs. A campaign that runs as one long turn sees no message
until the turn ends, so tell it to read its incoming messages after each scope unit. Name the
identity its commits carry. That is how the process was first exercised, on projects of
different kinds with sessions that had not seen it before. Their reports are where the
preflight, the checker's brief, the confirmer's outcomes and the two decisions above come from.

## Versioning

When changing a template, prefer adding to it over removing from it. The campaign reads the
JSON fields named under "Output contracts", so a field is renamed in the template and in
`campaign.md` together. A change to what a step must do is made in the guide first, and then
here.
