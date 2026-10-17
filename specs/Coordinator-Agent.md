---
status: Draft
last_updated: 2026-10-11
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

The Coordinator is an instance of the [persistent agent](Persistent-Agents.md) type,
addressed as `@coordinator`. Identity, lifecycle, forking, cost and compaction are
specified there; this document covers what is particular to the Coordinator.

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

The wide feed is derived from facts the substrate records, not a new reporting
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

Only the session class is produced today, and only per session: lifecycle events
in each session's event stream (with per-consumer cursors), and the notification
channel's session kinds. Nothing produces the other classes as events. The feed
therefore adds one producer and one log:

- **One producer for commits.** The server fetches the branches the workspace
  declares for each enrolled repository on a periodic sweep, and records each ref
  update (a branch created, advanced or deleted) and each newly reachable commit
  exactly once, a merge commit as a merge. The issue, plan and decision classes
  are derived from the paths those commits change — a file added to or deleted
  from `issues/`; a `:status:` or `:executive_summary:` change in
  `milestones/*.org`; an entry added to `specs/Glossary.md`; a file added under
  `specs/` — so a change that is never committed is never an event.
- **One log.** Session events and commit-derived events are appended to one
  workspace-ordered log, each with its class, kind, the artifact it names
  (session ID, commit SHA, path, milestone ID) and the time the substrate observed
  it. Each subscriber has a durable consumption checkpoint in that log; delivery
  and acknowledgement follow
  [Persistent Agents → Lifecycle](Persistent-Agents.md#lifecycle).

The Coordinator is thus a consumer of facts the substrate records — session state
and commits — which is what keeps it from becoming a tax on every other agent.

**Implemented (EP17, 2026-10-14).** The log is `workspace_feed_events`, ordered
per workspace, with `workspace_feed_checkpoints` holding each subscriber's
checkpoint (`ah_local_db::workspace_feed`). Each event records its fact under a
key unique in its workspace, so a replayed fact is never appended twice. Every
writer of `session_events` records the lifecycle events in the same transaction:
`session.started`, `session.awaiting_input`, `session.resumed` and
`session.ended`. The notification channel's `session.finished` and
`session.slow` are mirrored when they are published. A session whose task named
no workspace reaches no log. On hosted PostgreSQL the mirror reads the session's
row under forced row-level security, so request traffic appends session events
in the session organization's signed tenant transaction; a mirror that cannot
see the session is logged as an error, never skipped silently, and the
session's own event is still recorded. The commit producer is
`ah_rest_server::workspace_feed::CommitProducer`. Its first sweep of a repository
records the branch tips as a baseline and appends nothing. Later sweeps append
`commit` or `merge` for each newly reachable commit, then the events derived
from its paths: `issue.opened` and `issue.closed`, `milestone.status` and
`plan.executive_summary`, `glossary.entry` and `spec.added`. Each sweep ends with
`branch.created`, `branch.advanced` or `branch.deleted`. A force-push is a
`branch.advanced` with `forced` set. Merge commits derive no path events,
because the commits they bring in are recorded themselves. The producer reads
its repositories and branches from a `TrackedRepositorySource`.

The branches a workspace tracks are part of its repository membership
([Workspace Repositories → Tracked branches](Workspace-Repositories.md#project-materializer-protocol)).
The plain Git membership file declares them per repository with `track`; without
it the repository's `ref` is tracked when it is a branch of the remote, the
remote's `HEAD` branch when `ref` is absent, and nothing when it is a tag or a
commit. The Reprobuild adapter will track each repo fragment's `branch` (planned,
Workspace-and-Execution-Profiles WA2b). The materializer's `plan` reports them as
each repository's `track`.

**Implemented (EP17, 2026-10-15).** The server builds its
`TrackedRepositorySource` from the catalog and that membership
(`ah_rest_server::workspace_feed_sweep::CatalogTrackedRepositories`): for each
workspace whose enrollment is in force and accepted a revision, it plans every
project of the workspace's catalog from the resolution snapshot recorded for the
accepted commit in its project materializer directory (the catalog records the
commit, not the source's location, so the server plans what `ah workspace
materialize` or a launch resolved, as an execution profile preview does), and
each repository of the closure with a non-empty `track` is swept. A workspace
whose accepted commit nobody resolved yet has nothing to sweep. The server plans
with its built-in plain Git materializer, as previews do; planning through the
materializer a workspace names is planned with the Reprobuild adapter
(Workspace-and-Execution-Profiles WA2b). The sweep starts
with the server, runs at once and then every `workspace_feed_sweep_interval` (one
minute by default); a server without a project materializer directory (a
multi-tenant one that is not configured with one) does not start it. It is
tenant-global and runs on the background login. A multi-tenant server fetches
anonymous network URLs only (`https`, `http` and `git`), never a local path or
`file://`, and runs Git with only those transports allowed.

A multi-tenant server never fetches a tenant's URL with its own credentials
(Hosted-Tenant-Isolation, "The server's own credentials"): a tenant naming a
private repository the server's account can read would otherwise receive its
history in their log. Every Git process of its sweep starts from an empty
environment that keeps only `PATH`, the locale, the TLS trust anchors and the
egress proxy, with `HOME` and `XDG_CONFIG_HOME` in a fresh, empty, private
directory removed after the sweep, `GIT_CONFIG_NOSYSTEM=1` and
`GIT_CONFIG_GLOBAL=/dev/null` (the transport allow-list still applied with
`-c` and `GIT_ALLOW_PROTOCOL`), `credential.helper` and `http.extraHeader`
reset, no netrc, no Kerberos ticket cache, no askpass program, no prompt
(`GIT_TERMINAL_PROMPT=0`) and no SSH agent. SSH URLs (`ssh://` and the
scp-like form) are refused: SSH always authenticates, so an anonymous SSH
fetch reaches nothing, and the server has no trusted host key to check a
tenant's host against; its SSH command is still pinned to offer no identity
and trust no host key, as a second wall. Such a server therefore sweeps
public repositories only. A repository that needs a credential fails
visibly: the sweep logs it and reports it unreachable with Git's reason, and
records nothing for it. Scoped repository credentials, released for one
tenant's repository by the admission path planned with
Workspace-and-Execution-Profiles WA5, will make private repositories,
SSH ones included, reachable. Nor does a multi-tenant server lend a tenant its
network position (Hosted-Tenant-Isolation, "The server's network position"):
it resolves each repository's host once and refuses the repository, reported
unreachable with the address and its class and logged, when any address is
not globally routable (loopback, private, link-local and the cloud metadata
address, unique-local, carrier-grade NAT, multicast, documentation ranges and
the IPv6 forms embedding them) unless the operator allow-lists the host or
network with `workspace-feed.fetch-allow`. Git is pinned to the vetted
addresses (`http.curloptResolve`, or the address itself for `git://`), so DNS
rebinding cannot redirect the fetch, and follows no HTTP redirect
(`http.followRedirects=false`). A single-tenant server's repositories are its
operator's, and it fetches them with the operator's credentials, from
anywhere. Every
key of the feed's tables leads with the organization, so rows that another
organization writes under the same workspace identity neither collide with nor
reveal this workspace's positions, dedup keys, checkpoints or branch tips.

## What it is allowed to assert

The type's [citation discipline](Persistent-Agents.md#what-a-persistent-agent-may-assert)
applies. **A Coordinator that is wrong is worse than no Coordinator**, because a Manager
forked from it inherits its errors as background knowledge with no visible provenance.
So its claims carry the same discipline the notification channel applies to prose:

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
cancel sessions, and does not reassign work. This is enforced at launch, not only
asked for in its prompt: the Coordinator's session sees the workspace's
repositories read-only, can write only its activity index (below), and is refused
session control and task creation.

That restraint is deliberate: an agent with a longitudinal view and write access is an
agent that can make a longitudinal mistake everywhere at once. Messaging leaves the
decision with the session that owns the work.

An intervention states the observation and the evidence, not an instruction — "session
X is editing `vault.rs`, which session Y has been editing since 14:02; commits abc123
and def456" — because the receiving session knows things the Coordinator does not.

## Forking

The Coordinator is a [persistent agent](Persistent-Agents.md) in `fork` prompt mode:
a question sent to `@coordinator` is answered by a short-lived fork, by the
mechanism and under the cache rules the type spec defines. It forks for two
reasons:

1. **Starting a Manager from the Coordinator's latest state**, so it begins informed.
2. **Doing something bounded** — investigating one question, drafting one
   intervention — without spending its accumulated context on the digression. This
   is expected to be its common tactic: the Coordinator's context _is_ its product.

Forking makes the Coordinator's compaction quality load-bearing for every Manager
started from it, which is stated as a risk below.

## Cost, and compaction

The Coordinator is the **accumulating** kind of persistent agent, so the type
spec's [cost analysis](Persistent-Agents.md#cost) and
[compaction policy](Persistent-Agents.md#bounding-an-accumulating-agent-compaction)
apply unchanged: a fixed token budget, chosen from the fork constraint, compaction
with instructions toward references rather than recollection, and re-reading what
those references point at on wakeup.

Two Coordinator-specific consequences:

- **News-driven wakeups are the sparse-use worst case.** An oracle woken by events
  arriving further apart than the cache lifetime pays a full cache write per event.
  Wakeups should therefore be batched to the cache lifetime: deliver unread events
  together rather than one at a time, unless an event warrants an immediate
  intervention. An event warrants one when its kind is one the
  [notification channel](Agent-Notification-Channel.md) admits; it is delivered at
  once, with every other unread event.
- **The activity index belongs outside the Coordinator's context**, because
  re-reading it after compaction is what keeps an aggressive budget from steadily
  degrading the oracle. It is the workspace artifact `activity-index`, held by the
  server with its revisions as the [Spec Index](Spec-Index-Agent.md#the-index)'s
  index is, materialized into the Coordinator's working directory and stored as a
  new revision after each turn that changes it. It is not committed to a
  repository: a commit per update would be a version-control event in the
  Coordinator's own feed, and the Coordinator writes nothing to the repositories.

Its budget is the `context-token-budget` option of the `coordinator` practice.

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
Supervisor. The rename touched one prompt, one configuration key and one Glossary
entry, but it missed the sub-session role label: `SubSessionRole` and the server's
sub-session role check still accept `coordinator`; the milestone loop's
coordination phase (`ah-lib/loops/milestone-execution.ts`) and the `loop-driver`
planning strategy's reviewer-selection step still launch auditing sub-sessions with
it, the latter with its own prompt opening "You are a Coordinator Agent", which the
proxy's role detection maps to `coordinator`; and `ah review` launches its
conflict-resolution sub-session with it. None of them resolves a prompt from
`ah-lib/roles/` by that name today. Before the `coordinator` role gets a prompt
(`ah-lib/roles/coordinator/`), the label is retired: the coordination phase and the
reviewer-selection step launch `auditor`, the review conflict-resolution step
launches `implementation`, since it edits code, the reviewer-selection prompt and
the proxy's role detection stop using the old name, and the server refuses
`coordinator` as a sub-session role, so no sub-session can start as the oracle.

Two other uses of the word were deliberately **not** renamed, because they name
different kinds of thing and no reader confuses them with an agent: `ah review`'s
_coordinator branch_ and coordinator worktree, and `ManagedLaunchCoordinator` in
session supervision.

## Planned Changes: Coordinator Practice

☐ The built-in `coordinator` practice Extension declares this oracle as an
accumulating `[[persistent_agents]]` part instantiated per workspace, aliased
`@coordinator`, running the `coordinator` role in `fork` prompt mode on the
workspace feed (`feed = "workspace"`); its required `context-token-budget` option
supplies the compaction budget. The role prompt carries the citation discipline,
the intervention bar and the compaction instructions. Lifecycle, forking and cost follow
[Persistent Agents](Persistent-Agents.md). It is independent of the Auditor and of
automatic promotion. See
[Enabled Practices](Enabled-Practices.md#the-coordinator-practice).
