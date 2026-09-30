---
status: Draft
last_updated: 2026-09-30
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
   forking matters more here than for other roles: the Coordinator's context *is* its
   product, so anything that risks it should happen in a fork.

Forking makes the Coordinator's compaction quality load-bearing for every Manager
started from it. That is a real coupling and is stated as a risk below, not hidden.

## Cost, and compaction

A persistent agent fed everything is the most expensive shape in the system if left
alone, so:

- it is configured for **more aggressive compaction** than a working agent, because
  its value is a maintained *summary*, not a transcript;
- it should hold **pointers rather than content** wherever a pointer will do — an issue
  filename rather than the issue, a commit sha rather than the diff — which is the same
  discipline that keeps its assertions honest;
- being fed an event is not the same as reasoning about one. Most events should update
  its index and provoke no thought at all.

There is no compaction configuration surface today (`specs/Configuration.md` has none),
so this needs one. Until it exists, the Coordinator's cost is unbounded and that is the
first thing to fix before running one continuously.

## Risks, stated plainly

- **A wrong oracle propagates.** Every Manager forked from a mistaken Coordinator
  inherits the mistake without provenance. Mitigated by citation and by "I do not know",
  and not fully solved.
- **Compaction is lossy in an unknown direction.** What an aggressively compacted
  Coordinator forgets is not chosen by anyone. A duplicated effort it noticed on Monday
  may be gone by Friday.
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
*coordinator branch* and coordinator worktree, and `ManagedLaunchCoordinator` in
session supervision.
