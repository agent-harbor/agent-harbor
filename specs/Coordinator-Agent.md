---
status: Draft
last_updated: 2026-10-01
---

# The Coordinator Agent — a persistent oracle for a workspace

## Summary

Most projects need a **persistent** agent whose only job is to know what is going on.
It is fed news of everything that happens in the workspace — tasks launched, commits
landed, issues discovered, milestones closed, sessions stalled — and maintains enough
understanding to answer, at any moment, "what is the state of development here?".

It is not a worker. It writes no features and reviews no code. Its outputs are an
**overview on demand**, and **interventions** when it observes that two efforts
duplicate each other, conflict with each other, or contradict a decision already
taken. It intervenes by messaging the sessions concerned.

A Manager agent can consult it as an **oracle**, and a Manager session can be started
by **forking the Coordinator at its latest state**, so the Manager begins already
knowing the project rather than rediscovering it.

## Motivation

A workspace running several sessions has no reader of the whole. Each session sees its
own task; the Manager sees the decision in front of it; the notification channel
deliberately delivers almost nothing, because its consumer is a working agent whose
context is precious. Nobody is accumulating the longitudinal picture, so the failures
that only a longitudinal view catches go uncaught:

- two sessions implementing the same thing, neither aware of the other;
- a session acting on a decision a later session reversed;
- a defect filed twice because the second filer could not find the first record;
- work begun against a milestone another session has already closed.

Every one of those is cheap to see if somebody is watching continuously and expensive
to see from inside any single session. This campaign produced a live instance: an
issue was filed, then narrowed three times over two hours as measurements came in
(design question → CLI gap → registration gap → missing capability), and each
narrowing was found by accident rather than by anyone holding the thread.

## The two subscriptions, and why they differ

This is the design's load-bearing distinction, and it resolves what looks like a
contradiction with [Agent-Notification-Channel.md](Agent-Notification-Channel.md).

That channel is **deliberately narrow**. Its § "Keeping the bar high" exists because
its consumer is an agent trying to do something else, and every admitted event spends
that agent's attention. Three classes are admitted and nothing more.

The Coordinator is the opposite case: consuming news **is** its work, so its budget for
news is its whole budget. It therefore subscribes to a **wide** feed — the workspace
event stream — while a working agent subscribes to the **narrow** one.

Same substrate, two subscriptions, sized by what the consumer is for. A working agent
must not be told about every commit; the Coordinator must not be told about only three
kinds of thing.

It follows that adding the Coordinator is **not** a reason to widen the notification
channel, and pressure to widen it should be answered by pointing a reader at the
Coordinator instead.

## What it is fed

The wide feed is the workspace's existing durable events, not a new reporting
obligation on other agents:

- **sessions**: started, finished, slow, stalled, cancelled — the notification channel's
  own kinds, plus the ones too routine to admit there;
- **version control**: commits landing on tracked branches, branches created and
  merged, pushes;
- **issues**: a file appearing in or disappearing from `issues/` (see
  [Recording-Issues](../ah-lib/guides/Recording-Issues.md) — closing an issue is
  deleting its file, so both directions are observable);
- **plans**: milestone status transitions and `:executive_summary:` changes in
  `milestones/*.org`;
- **decisions**: additions to the canonical-terms registry
  ([Glossary.md](Glossary.md)) and to specs.

All of these are already produced. The Coordinator is a consumer of facts the
substrate already records, which is what keeps it from becoming a tax on every other
agent.

## What it is allowed to assert

**A Coordinator that is wrong is worse than no Coordinator**, because a Manager forked
from it inherits its errors as background knowledge with no visible provenance. So its
claims carry the same discipline the notification channel applies to prose:

- An overview **cites artifacts**: session ids, commit shas, issue filenames, milestone
  ids. "Two sessions are editing the credential vault" is only useful with the two ids.
- What it remembers is `Trust::External` with respect to whatever it read. It has read
  agent prose and repository content; neither becomes substrate-authored by passing
  through it.
- It must be able to say **"I do not know"**. An oracle that always answers is an
  oracle that guesses, and a guess inherited by a forked Manager is indistinguishable
  from a fact.

## How it intervenes

Only by messaging the sessions concerned, using the existing cross-agent messaging
surface (`ah agent command message`, see
[Cross-Agent-Messaging.md](Cross-Agent-Messaging.md)). It does not edit code, does not
cancel sessions, and does not reassign work.

That restraint is deliberate: an agent with a longitudinal view and write access is an
agent that can make a longitudinal mistake everywhere at once. Messaging leaves the
decision with the session that owns the work.

An intervention states the observation and the evidence, not an instruction — "session
X is editing `vault.rs`, which session Y has been editing since 14:02; commits abc123
and def456" — because the receiving session knows things the Coordinator does not.

## Forking

Two uses, both relying on the existing session-fork machinery
(`crates/ah-core/src/session_forker.rs`):

1. **Starting a Manager from the Coordinator's latest state**, so it begins informed.
2. **The Coordinator forking itself** to do something bounded — investigate one
   question, draft one intervention — without spending its own accumulated context on
   the digression. This is expected to be its common tactic, and it is the reason
   forking matters more here than for other roles: the Coordinator's context _is_ its
   product, so anything that risks it should happen in a fork.

Forking makes the Coordinator's compaction quality load-bearing for every Manager
started from it. That is a real coupling and is stated as a risk below, not hidden.
It also has a quantitative consequence, because a fork inherits the parent's context:
it is what sets the compaction budget in the next section, rather than the size of the
context window.

## Cost, and compaction

A persistent agent fed everything is the most expensive shape in the system if left
alone. Two separate things go wrong, they call for different numbers, and only the
second one sets the budget.

**Lifetime cost grows faster than news volume.** Context grows roughly linearly in the
number of events consumed, and every event re-reads the whole accumulated prefix, so
cost over the agent's life is _quadratic_ in news volume. Prompt caching changes the
constant and not the shape: a cache read is a fraction of base input price, which buys
a discount on a curve that still bends upward. Only a ceiling on context makes the cost
linear in the news. This is why "the context window has not filled yet" is not a reason
to defer compaction — by the time the window is the binding problem, most of the money
has already been spent.

Sparse wakeups make this worse rather than better. An oracle woken by news arriving
further apart than the cache TTL pays a cache _write_ on its entire prefix for each
event, and a write costs more than uncached input does. A large-context agent woken
every twenty minutes is close to the worst case for caching: it pays the write premium
repeatedly and rarely collects the read discount.

**A fork inherits the parent's context, so the Coordinator's size is a tax on every
fork.** This is the binding constraint. Both uses in § "Forking" hand the child
whatever the parent is carrying, deducted from the child's window before it has read a
single file, so a Coordinator sitting at eighty per cent occupancy is individually
healthy while producing forks with no room to work — and forking is supposed to be its
common tactic. The usual policy of compacting when nearly full is therefore precisely
wrong here. The ceiling is _the window minus what a real task needs_, not a fraction of
the window.

### The policy: a fixed token budget

Deliberately not clever:

1. The Coordinator accumulates news until its context reaches a configured token budget.
2. On reaching it, it compacts, with instructions (below).
3. It continues.

No adaptive sizing, no tracking which events turned out to be valuable, no compaction
scheduled around anticipated forks, no separate treatment of the fork's own context.
Each of those is defensible and none earns its mechanism: one number is predictable,
tunable, and fails visibly. Choose the number from the fork constraint above, since it
is the smaller of the two.

### Why the compaction carries instructions

Compaction is lossy in a direction nobody chooses (§ "Risks, stated plainly"), so the
instructions exist to aim the loss rather than to reduce it. They push the compacted
form toward **references instead of recollection**: an issue filename rather than the
issue's argument, a commit sha rather than a description of the diff, a milestone id
rather than its deliverables.

That is the same discipline that keeps the Coordinator's assertions honest
(§ "What it is allowed to assert"), and the overlap is not a coincidence: a claim that
cites an artifact is a claim that can be re-derived from the artifact.

The other half of the mechanism is on the read side. **On wakeup the Coordinator
re-reads the files its compacted context points at** instead of trusting what it
remembers about them. Compaction then costs a re-read rather than a fact, which is what
keeps an aggressive budget from steadily degrading the oracle, and it is the reason the
activity index belongs in the repository rather than only in the agent's context.

This does not make compaction safe, and the spec should not pretend it does. Anything
the Coordinator noticed but never wrote down is gone at the budget boundary: a
duplicated effort observed on Monday is absent on Friday unless it became a message or
a file. The mitigation is writing it down, not remembering harder.

### What is missing

Both are prerequisites to running one continuously.

**There is no implemented compaction configuration surface.** [Configuration.md](Configuration.md)
defines no compaction keys; its only occurrence of the word is an unrelated "Compact
Agent Catalog". The budget above is a number with nowhere to live.

**There is no uniform way to trigger compaction.** Compaction is a client-side
operation on a client's own context, so it is largely not expressible in the LLM API
stream: the Active Proxy cannot cause one, and its `proxy-inject` tier can only ask an
agent to do something the agent already has a way to do. None of the agents surveyed
exposes compaction as a _tool_ the model can call, so a budget cannot be enforced by
the agent itself — it is substrate work, per agent, in the same shape as the capability
tiers in [Agent-Notification-Channel.md](Agent-Notification-Channel.md):

| Agent           | How the substrate triggers it                                                                                      | How it observes one                                                   |
| --------------- | ------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------- |
| **Codex CLI**   | Programmatic: `Op::Compact` in the submission protocol, `thread/compactStart` over the app-server JSON-RPC surface | `ContextCompacted` event, `PreCompact`/`PostCompact` hooks            |
| **Claude Code** | Terminal only: `/compact <instructions>` driven into the session's pty                                             | `PreCompact` hook, with `trigger` distinguishing `manual` from `auto` |
| **Gemini CLI**  | Terminal only: `/compress` — note the different verb                                                               | not surveyed                                                          |

Two consequences for the design. Claude Code's manual `/compact` accepts exactly the
instructions this policy needs — its `PreCompact` hook input records them as
`custom_instructions`, "from what the user passes into `/compact`"
([Claude-Code-Hooks.md](3rd-Party-Agents/Claude-Code-Hooks.md)) — so the instruction
channel exists wherever the trigger does. And the verb is not guessable across agents,
so this table is a survey to be extended per agent, not a default to assume.

Codex is the partial exception worth noting: its compaction involves a remote
`/responses/compact` call, so a proxy can _observe_ Codex compaction even though it
cannot initiate compaction anywhere.

## Risks, stated plainly

- **A wrong oracle propagates.** Every Manager forked from a mistaken Coordinator
  inherits the mistake without provenance. Mitigated by citation and by "I do not know",
  and not fully solved.
- **Compaction is lossy in an unknown direction.** What an aggressively compacted
  Coordinator forgets is not chosen by anyone. A duplicated effort it noticed on Monday
  may be gone by Friday. Partly mitigated by compacting toward file references and
  re-reading them on wakeup (§ "Cost, and compaction"), which bounds the loss to
  whatever was never written down — and not at all mitigated for that remainder.
- **Intervention is interruption.** A Coordinator that messages too readily becomes the
  spam the notification channel is built to prevent, one level up. The same high bar
  applies, and "I noticed something" is not a reason to send.
- **Naming.** "Coordinator" is already taken — see below.

## The name, and the role that used to hold it

"Coordinator" was already taken, and has been reassigned to this role.

[Glossary.md](Glossary.md) previously defined **Coordinator** as the ephemeral agent
that runs after an implementation session to check deliverables against evidence and
select reviewers. That role is now the **Auditor** (`ah-lib/roles/auditor/`,
`[prompts.roles.auditor]`), renamed on 2026-09-30 with the rename recorded in the
Glossary as that registry's convention requires.

"Auditor" was chosen because this project's own prose already called the activity an
audit — "the M24 audit found eleven of their deliverables unimplemented" — and because
its prompt describes exactly an audit: "Scope & Verification Accounting", "purely
analytical reconciliation", "never alter code or milestone status", reporting to the
Supervisor. The rename cost almost nothing: no Rust code named the role, so it touched
one prompt, one configuration key and one Glossary entry.

Two other uses of the word were deliberately **not** renamed, because they name
different kinds of thing and no reader confuses them with an agent: `ah review`'s
_coordinator branch_ and coordinator worktree, and `ManagedLaunchCoordinator` in
session supervision.

## Planned Changes: Coordinator Practice

☐ `practices.coordinator.enabled` maintains this persistent workspace oracle;
`practices.coordinator.context-token-budget` supplies its compaction budget.
The server creates/resumes one durable workspace session, checkpoints the wide-feed
cursor, and pauses/resumes ingestion on disable/re-enable. This is independent
of the Auditor and automatic promotion workers. See
[Enabled Practices](ah-lib/Enabled-Practices.md#coordinator-practice) and
[Server-Initiated Workflows](Server-Initiated-Workflows.md#persistent-coordinator).
