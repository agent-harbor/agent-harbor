---
status: Draft
last_updated: 2026-11-25
---

# Operator Remedies

> **Status:** ☐ Proposed 2026-11-24; operator answers of 2026-11-25 recorded
> in [Operator-Capacity.md](Operator-Capacity.md). Nothing here is
> implemented. Serves
> [FBAL-REQ13](Fleet-Balance.md#fbal-req13-an-operator-deficit-is-remedied-by-dreaming-and-an-interview-that-codifies-policy).
> Part of the [Fleet Balance](Fleet-Balance.md) suite. Record, lifecycle,
> autonomy and spend rules: [Remedies.md](Remedies.md). What is measured:
> [Operator-Capacity.md](Operator-Capacity.md).

## Summary

When operator capacity binds, quota, executors and ready work are available
but sessions wait on the operator: more of the other three only lengthens the
queue. The remedies here never ask the operator to answer faster. They reduce
how much of the operator each session needs, so the same person sustains more
sessions:

- answers the manager may already give are given by it, and work that needs
  the operator least runs first;
- **dreaming** sessions examine past sessions to find the decisions the
  operator keeps making by hand;
- an **operator interview** asks the operator the few questions whose answers
  let the manager decide alone next time, drawn from what dreaming found and
  from first-principles analysis of the software being built;
- the answers are **codified** as policies in the manager's behavior files,
  the repository specs, or the [workspace knowledge base](#the-workspace-knowledge-base).

_Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-REQ16](Fleet-Balance.md#fbal-req16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted))._
The operator: "The ultimate bottleneck is decision making. When the operator
is present, their time is used to steer sessions that need steering. More
detailed specs reduce the need for steering. well defined issues with clear
verification criteria can often be fixed without steering." These remedies
are where the suite's chain ends
([Fleet-Balance.md → Objective and the end state](Fleet-Balance.md#objective-and-the-end-state)):
inference, compute and backlog can be bought or built, decisions cannot, so
once the operator binds the only growth left is in how much steering each
session needs, the attention `a` of
[Balance-Model.md → Operator supply](Balance-Model.md#operator-supply-o).
Four levers lower it, and the remedies here and in
[Backlog-Remedies.md](Backlog-Remedies.md) pull them:

- **Detailed specs**: a session that implements a spec which already
  answers its questions asks fewer. The interview's first-principles
  questions and codification into repository specs serve this.
- **Well-defined issues with clear verification criteria**: an issue that
  states how its fix is verified can often be fixed without steering. Hunted
  issues become ready only with a failing test
  ([FBAL-REQ10](Fleet-Balance.md#fbal-req10-a-hunted-finding-is-provisional-until-a-test-demonstrates-it)),
  and triage states the criteria when an issue lacks them
  ([Backlog-Remedies.md → Intake](Backlog-Remedies.md#5-intake)).
- **Codified policies**: dreaming finds the decisions the operator keeps
  making, and the interview turns them into policies.
- **The manager's autonomy**: delegation and autonomy changes let the
  manager answer what the policies cover.

Like the backlog remedies, every remedy here is free in money. Dreaming costs
quota and compute, which an operator deficit leaves unused; the interview
costs a bounded slice of the operator's time, offered with the time it is
expected to save.

The operator, 2026-11-24 (verbatim, typos included):

<!-- cspell:disable -->
<!-- markdownlint-disable MD028 -- consecutive verbatim operator quotes -->

> The proposed ready for management capacity deficits could be
> dreaming/traiting sessions, followed by interview of the operator aiming to
> codify certain policies of the project in the behavior files of the
> manager, repo specs or the workspace knowledge base (a set of wiki-like
> documents it can maintain in the workspace, typically made discoverablf from
> the behavior files as annotated links, similar to skill files).

> By dreaming and training, I refer to the practice of examining past sessions
> to learn from them

> The interview can also be informed just from first principle thinking
> regarding the software being implemented, aiming to ask questions that will
> allow the manager to become more autonomous in the future

<!-- markdownlint-enable MD028 -->
<!-- cspell:enable -->

## Catalogue

| #   | Action                       | When it is generated                                                                                  | Highest autonomy                           |
| --- | ---------------------------- | ----------------------------------------------------------------------------------------------------- | ------------------------------------------ |
| 1   | `operator.delegate`          | Waiting items the manager's autonomy policy lets it answer, or answer with a draft                    | `execute` within the autonomy policy       |
| 2   | `operator.prefer_autonomous` | Ready work differs in its expected operator load                                                      | `execute`                                  |
| 3   | `operator.dream`             | The operator bound for `fleet.balance.window`, or `operator.dream.interval` passed since the last one | `execute` within the dreaming budget       |
| 4   | `operator.interview`         | An interview agenda has questions whose expected saving exceeds their asking time                     | `prepare` (the operator answers)           |
| 5   | `operator.autonomy`          | Dreaming found an item class the operator approves unchanged nearly always                            | `prepare` (the change needs the operator)  |
| 6   | `operator.away_work`         | Compute or inference went unused during the operator's away windows ([Away-Hours.md](Away-Hours.md))  | `prepare` (the operator sends the request) |

Their summary lines ([Remedies.md → The summary line](Remedies.md#the-summary-line))
all say the outcome the operator wants, a fleet that needs less of them,
then the action (`operator.away_work`, whose outcome is the away hours, has
its own):

| Action                       | Summary                                                                                              |
| ---------------------------- | ---------------------------------------------------------------------------------------------------- |
| `operator.delegate`          | Make Agent Harbor more autonomous by letting the manager answer routine permission prompts           |
| `operator.prefer_autonomous` | Make Agent Harbor more autonomous by starting the ready work that needs you least first              |
| `operator.dream`             | Make Agent Harbor more autonomous by learning from last week's sessions overnight                    |
| `operator.interview`         | Make Agent Harbor more autonomous by taking the operator interview: 9 questions from last week       |
| `operator.autonomy`          | Make Agent Harbor more autonomous by letting the manager approve dependency bumps you always approve |
| `operator.away_work`         | Use the hours you're away by asking the manager to plan for them (about 60 session-hours a night)    |

When the operator binds, the manager already resolves most blocked
sessions and the operator already puts in a full load, `backlog.unblock` is
not offered, and these remedies are what is left before the practical
limit. _Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-REQ16](Fleet-Balance.md#fbal-req16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):_
they are no longer optional ("If you have time"): the fleet is
[near the practical limit](Remedies.md#near-the-practical-limit), and the
presentations reassure, only once none of them is left unaddressed (done,
verified, unverified, or under a standing "Don't suggest this again" rule).
Until then they are listed under "What's left before the practical limit",
the first one highlighted.

The away-hours remedy, for accounts and machines that idle while the
operator is away, is specified in [Away-Hours.md](Away-Hours.md).

Under an operator deficit, [`backlog.unblock`](Backlog-Remedies.md#1-unblock)
(which asks for the operator's attention) is ranked after these: the
operator's attention is the scarce resource, so the first remedies spend
something else.

### 1. Delegate

Lists the waiting items the fleet manager may answer under the workspace's
autonomy policy (`.ah/autonomy.md`,
[FM-REQ30](../Manager-Agent.md#fm-req30-self-adjusting-manager-autonomy-driven-by-operator-response-time-and-concurrent-session-count))
and prepares drafted answers for the others, on the answering timeline of
[Agent-Question-Automation.md](../Agent-Question-Automation.md#the-answering-timeline).
FM-REQ30's autonomy already rises as the operator's response time grows; it
reads the latencies of [Operator-Capacity.md → S1](Operator-Capacity.md#s1-response-latency).
A drafted answer the operator sends unchanged costs a glance instead of a
composition, which lowers the handling time.

### 2. Prefer autonomous work

Each ready item gets an **expected operator load**: the attention per
session-hour that sessions of its kind and project needed over the footprint
window (a plan whose specs have open questions needs more; an
[adversarial test](Issue-Hunting-Campaigns.md) for a provisional issue needs
little). While the operator binds, the fleet manager starts the lowest-load
ready work first, which raises the throughput the same operator sustains. It
never starts work the operator's
[inbox priority](../Inbox-Prioritization.md#session-priority) would rank
above what waits, and it never holds back work to wait for the operator.

### 3. Dream

A **dreaming session** (also called a **training session**) examines past
sessions to learn from them. It is an ordinary agent session started by the
fleet manager with the dreaming role and a read-only view of the workspace's
session history. Its inputs, since the previous dreaming session of the
workspace (at most `operator.dream.lookback`, default 30 days):

- the **questions the operator answered**: each operator item, its kind, the
  context the session gave, and the operator's answer;
- **corrections**: interruptions and steering messages, Request Changes and
  the undo or revert of an agent's change
  ([FM-REQ29](../Manager-Agent.md#fm-req29-at-a-glance-review-and-post-hoc-undorefinement-for-requirement-and-wide-blast-radius-changes)),
  and drafted answers the operator edited before sending;
- **repeated feedback**: review comments and voice feedback that recur
  across sessions or projects;
- the session transcripts around each of these, and the operator-capacity
  statistics of S1 and S2 (which item kinds and projects cost the most
  waiting). Attention signals (S3 to S6) are not inputs.

It looks for **recurring decisions**: the operator answered the same kind of
question the same way several times, corrected the same kind of mistake, or
repeated the same feedback. Each finding becomes a **candidate policy**: a
statement in the operator's terms, the evidence (sessions, quoted answers and
dates), how often it recurred, the estimated operator time it would have
saved, its proposed destination ([Codification](#codification)), and any
counter-examples. A pattern with counter-examples becomes a question for the
interview rather than a policy.

Dreaming writes no policy itself. It writes the candidates into an
[interview agenda](#the-interview-agenda) and one Manager Journal entry, and
ends.

Dreaming differs from the two existing distillation paths. Spawn-to-Distill
([FM-REQ28](../Manager-Agent.md#fm-req28-evaluating-every-operator-message-for-requirements-manager-behavior-or-host-memory-spawn-to-distill))
evaluates each operator message as it arrives, so it sees what the operator
said once; dreaming sees what the operator did across many sessions,
including patterns no single message states. Memory consolidation
([Agent-Memory.md](../Agent-Memory.md)) tidies the agents' own notes;
dreaming may read those notes as evidence, but what it proposes reaches a
policy only through the operator.

**Bounds.** A dreaming session spends at most `operator.dream.budget`
(default 2 session-hours), runs on capacity the balance shows as slack, and
is skipped when the previous agenda still has unanswered questions older than
its interval. Its quota use is a hunting-like use of surplus, so perishable
quota raises its urgency ([Balance-Model.md → Perishable surplus](Balance-Model.md#perishable-surplus)).

### 4. Interview

An **operator interview** is a short, bounded conversation in which the
manager asks the operator questions whose answers let it decide alone in the
future. **Its goal is the manager's autonomy**: every question is asked
because its answer is expected to remove future operator items, and its
success is measured by how many fewer reach the operator.

Questions come from two sources, and an interview needs only one of them:

- **(a) Findings of dreaming**: candidate policies to confirm, reword or
  reject, and recurring decisions with counter-examples to settle.
- **(b) First-principles analysis of the software being built**: the manager
  reads the workspace's specs, architecture, plans and open questions, and
  asks what the operator will predictably be asked later: open design
  decisions and Open Questions sections; trade-offs the architecture implies
  (compatibility, performance budgets, dependency policy, test depth, public
  API stability, security posture); decisions each plan's remaining
  milestones will reach; and where two governing specs leave a choice open.
  An interview from this source can run without any preceding dreaming
  session, for example when a new project or initiative starts.

#### Choosing and ordering questions

A question is a candidate only when no behavior file, spec, knowledge-base
page or standing "ask me each time" rule already answers it (the manager
searches them first, with the Semantic Index). Each candidate is scored:

```text
saving   = expected_items_avoided_per_month × median_handling_seconds(kind)
risk     = 1 + consequence weight of the decision class (below)
priority = saving × risk × confidence / expected_asking_seconds
```

- `expected_items_avoided_per_month`: for source (a), the recurrence the
  dreaming session observed; for source (b), the decisions the remaining
  milestones and open questions are expected to raise, estimated by the
  manager and labelled an estimate.
- **Risk.** Decisions whose mistake is costly to undo (irreversible actions,
  money, security and credentials, public communication, architecture and
  public APIs) weigh more: without a policy the manager must escalate each of
  them, and a wrong guess is expensive. The weights are in
  `operator.interview.risk-weights`.
- `confidence` (0 to 1): how likely an answer is to settle the class. A
  pattern the operator followed every time is a quick confirmation; a
  question about taste may not generalise.
- `expected_asking_seconds`: reading the context plus answering, from the
  handling times of similar items.

The agenda holds the highest-priority questions that fit
`operator.interview.max-minutes` (default 15), grouped by topic so the
operator stays in one context, the confirmations first because they are
fastest. A question whose `saving` over three months is less than its asking
time is not asked.

#### Running the interview

The interview is a remedy at `prepare`: Agent Harbor prepares the agenda and
offers it with its expected saving ("Answer 8 questions, about 12 minutes,
expected to save about 40 minutes a week"). The operator starts it when they
choose, from the remedy, the inbox item, the manager conversation or a voice
call ([Voice-Channel.md](../Voice-Channel.md)). It is offered when the
operator is present and their queue is short (verdict `room` or `ok`), not in
the middle of an overwhelmed hour.

Each question shows the context, the proposed policy wording and its
evidence, and takes one of: **Accept**, **Edit** (the operator's wording
replaces the proposal), **Reject** (recorded, so dreaming stops proposing
it), **Ask me each time** (a standing rule that the class stays with the
operator, also recorded), or **Skip** (back to the agenda). The operator can
stop at any question; what was answered is codified. The manager may ask one
follow-up where an answer leaves the scope unclear (which projects, which
kinds of change).

### 5. Autonomy

Where dreaming finds an item class the operator approves unchanged nearly
always (`operator.autonomy.approval-share`, default 95 % over at least 20
items), the remedy prepares an edit to `.ah/autonomy.md` that lets the
manager decide that class, with the evidence. The edit is a wide-blast-radius
change ([FM-REQ29](../Manager-Agent.md#fm-req29-at-a-glance-review-and-post-hoc-undorefinement-for-requirement-and-wide-blast-radius-changes))
and needs the operator's acceptance; it is often asked as an interview
question instead.

### 6. Away work

_Proposed 2026-11-25._ When the operator's away windows leave compute or
inference unused, measured over a week and whatever policies exist, the
remedy asks the fleet manager to set up away-hours work: fixing filed issues,
hunting for more, and whatever else suits the fleet. It sends the manager a
request with the evidence and the guide
[`ah-lib/guides/Away-Hours-Work.md`](../../ah-lib/guides/Away-Hours-Work.md),
and stops being offered once the capacity is used, by any policy. The
evidence, the remedy and the `fleet.away_spare` condition policies react to
are specified in [Away-Hours.md](Away-Hours.md).

## Codification

Every accepted or edited answer is written to one destination, chosen by
what it governs:

| Destination                                                                                                                                                                                                         | What goes there                                                                                                                                                                                                                                                                                                             |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Manager behavior files** (`AGENTS.md`, `.ah/manager/*.md`, `.ah/autonomy.md`, [FM-REQ22](../Manager-Agent.md#fm-req22-unified-three-part-manager-context-workspace-index-manager-behavior-files-manager-journal)) | How the manager decides, answers, escalates and delegates: autonomy thresholds, which classes it answers alone, how it routes work                                                                                                                                                                                          |
| **Repository specs**                                                                                                                                                                                                | What the product must do and how it is designed: an operator answer that is a requirement becomes a requirement in the operator's words, a design decision becomes spec text, under the workspace's approval policy ([FM-REQ50](../Manager-Agent.md#fm-req50-the-approval-policy-decides-which-requirements-land-approved)) |
| **[Workspace knowledge base](#the-workspace-knowledge-base)**                                                                                                                                                       | Everything else durable and workspace-wide: conventions, preferences, procedures, the reasons behind decisions, facts about the projects and their environment                                                                                                                                                              |

- Each codified policy records its provenance: the interview's date, the
  question, the operator's answer verbatim, and the evidence it came from.
- The codifying session writes one Manager Journal entry naming the files it
  changed, so the next spawned manager session reads it
  ([FM-REQ23](../Manager-Agent.md#fm-req23-new-journal-entries-reach-the-next-spawn-scoped-per-manager)).
- Edits to behavior files are wide-blast-radius changes and show in the
  review surfaces with Undo (FM-REQ29).
- Host-specific facts go to host memory, as FM-REQ28 rules, and never to
  these destinations.

## The interview agenda

One file per agenda, `.ah/interviews/<YYYY-MM-DDTHH-MM-SSZ>-<slug>.md` in the
workspace root repository, written by dreaming sessions and by the manager's
first-principles analysis: frontmatter with `source` (`dreaming`,
`first_principles` or both) and `status` (`open`, `in_progress`, `done`),
then one section per question with its score, context, proposal, evidence
and, once answered, the answer and where it was codified. It is the
remedy's evidence, and the record of what the operator decided.

## The workspace knowledge base

The **workspace knowledge base** is a set of wiki-like documents the manager
maintains in the workspace: one page per topic, written for agents and
readable by people, holding the workspace's confirmed knowledge that is not a
product spec and not the manager's own behavior.

- **Where.** `knowledge-base-dir` (default `.ah/knowledge/` in the workspace
  root repository, on the same always-latest branch model as the Manager
  Journal, so a policy reaches every workspace at once). One Markdown file per
  topic, linked to each other as a wiki.
- **Page.** Frontmatter with `title`, `summary` (one line: what the page
  covers and when to read it), `applies_to` (projects, paths or kinds of
  decision), `last_confirmed` and `sources` (the interviews and sessions it
  came from), then the content.
- **Discovery by annotated links.** The pages are not in any session's seed.
  The index is: an annotated list of links in a behavior file
  (`.ah/manager/knowledge.md`, listed in `manager-behavior-paths`) and the
  same list, or a link to it, in `AGENTS.md` so worker sessions find it. Each
  entry is a link and its annotation, which says when to read the page, as a
  skill file's description says when to load the skill
  ([Extensions.md](../Extensions.md)):

  ```markdown
  - [Dependency policy](../knowledge/dependencies.md): read before adding,
    upgrading or removing a dependency in any project.
  - [Release process](../knowledge/releases.md): read before tagging,
    publishing or announcing a release.
  ```

  This keeps the seed small and its cache prefix stable
  ([FM-REQ25](../Manager-Agent.md)), while every agent knows what exists and
  when it applies.

- **Maintenance.** Only the manager (or a session it starts) edits pages: it
  merges duplicates, splits pages that grow past one topic, updates
  `last_confirmed` when the operator reconfirms, and keeps the index in step.
  `ah lint` checks that every page is linked from the index, every link
  resolves, and every page has its frontmatter. The Semantic Index indexes the
  pages as `doc_type: "knowledge"`.
- **Relation to Agent Memory.** [Agent Memory](../Agent-Memory.md)
  (`.ah/memory/`) holds what agents noted for themselves, unconfirmed. The
  knowledge base holds what the operator confirmed or a page the manager
  maintains from confirmed sources. Dreaming may read memory as evidence; a
  note becomes knowledge only through the interview.

## Who acts

- The fleet manager runs actions 1 to 3 at `execute` within its grants and
  the workspace's autonomy policy, and starts a dreaming session when the
  operator has bound for `fleet.balance.window` or the dreaming interval
  passed.
- The manager prepares interview agendas and autonomy edits; the operator
  answers or accepts them.
- With `operator.interview.first-principles = "on-new-initiative"` (the
  default), the manager also prepares a source-(b) agenda when a new project
  or initiative is approved, before its first plan runs; `"off"` disables it.

## Verification

An operator remedy is `verified` when, within `fleet.balance.verify-window`
for operator remedies (default 7 days, because the effect shows only as new
sessions meet the codified policies), the operator supply has grown by at
least half the option's `effect_sessions`, or the attention per session-hour
`a` fell by the corresponding share. An interview is also reported with the
policies it codified and, after the window, how often the operator items of
their classes recurred compared with before.

## Configuration

```toml
[fleet.balance.remedies.operator]
dream.interval = "7d"
dream.lookback = "30d"
dream.budget = "2h"                     # session-hours per dreaming session
interview.max-minutes = 15
interview.first-principles = "on-new-initiative"   # | "off"
interview.risk-weights = { irreversible = 3, money = 3, security = 3, public = 2, architecture = 2, other = 0 }
autonomy.approval-share = 0.95
autonomy.min-items = 20
verify-window = "7d"

[workspace]
knowledge-base-dir = ".ah/knowledge"
```

## Testing Strategy

- **Dreaming.** A fixture history in which the operator answered the same
  dependency question the same way four times and corrected the same test
  mistake twice yields two candidate policies with their evidence, and no
  policy file is changed. A pattern with one counter-example becomes a
  question, not a policy.
- **First principles.** A fixture workspace whose spec has two Open
  Questions and whose plan's next milestone touches a public API yields an
  agenda with those questions and no dreaming source.
- **Ordering.** Table-driven: higher saving, risk and confidence rank first;
  a question already answered by a knowledge-base page or covered by an "ask
  me each time" rule is not asked; the agenda fits `max-minutes`.
- **Codification.** Accept writes the policy to the destination its class
  names, with provenance and one journal entry; Reject and "ask me each
  time" are recorded and suppress the proposal in the next dream.
- **Knowledge base.** `ah lint` fails on a page missing from the index, a
  dangling annotated link, or missing frontmatter.
- **End to end.** With a scripted operator who answers slower than the
  target, the operator binds; after an interview codifies a policy that
  covers the fixture's most frequent question, the next run's sessions raise
  fewer operator items, `a` falls and the remedy is `verified`.
