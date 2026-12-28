---
status: Draft
last_updated: 2026-11-29
---

# Workspace Feed

## Summary

The workspace feed is one ordered log, per workspace, of the facts the substrate
records about it: session lifecycle, commits on tracked branches, and the issue,
plan and spec changes those commits carry. A reader subscribes with a durable
checkpoint and is told what happened since. Its consumer is the
[fleet manager](Manager-Agent.md#the-fleet-manager), whose job is to know what is
going on everywhere.

This text was specified as the input of the [Coordinator](Coordinator-Agent.md),
which the fleet manager supersedes. The feed itself is implemented (EP17) and is
unchanged by that move; only its consumer changed.

## Two subscriptions, sized by the consumer

The [agent notification channel](Agent-Notification-Channel.md) is deliberately
narrow: its consumer is an agent doing something else, and every admitted event
spends that agent's attention, so only three classes are admitted. The fleet
manager is the opposite case: consuming news **is** its work, so it subscribes to
this wide feed, while a working agent subscribes to the narrow one.

Same substrate, two subscriptions. A working agent must not be told about every
commit; the fleet manager must not be told about only three kinds of thing. A
consumer that has a reason to want wide news is a reason to subscribe it to this
feed, never a reason to widen the notification channel.

## What the feed carries

The wide feed is derived from facts the substrate records, not a new reporting
obligation on other agents:

- **sessions**: started, finished, slow, stalled, cancelled — the notification channel's
  own kinds, plus the ones too routine to admit there; ☐ and the hub's two Manager
  wakes, `session.edit_drought` and `session.input_overdue` (_Approved 2026-12-19
  by ZK (NI wake delivery)._; [Manager-Agent.md § Triggers](Manager-Agent.md#triggers));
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

- **One producer for commits.** The workspace-level
  [repository state fetcher](Repository-State-Fetcher.md) fetches each enrolled
  repository; the producer compares the branches the workspace declares with
  what it last recorded, and records each ref update (a branch created,
  advanced or deleted) and each newly reachable commit exactly once, a merge
  commit as a merge. The issue, plan and decision classes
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

A subscriber is thus a consumer of facts the substrate records — session state
and commits — which is what keeps the feed from becoming a tax on every other agent.

**The fetch half is the repository state fetcher's** (planned for RSF-M2 and
approved 2026-11-19 by operator, relayed by fm-mgr, this wording 2026-11-24,
R8; implemented in RSF-M2, the description below amended in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._). The producer's fetching was generalized into the
workspace-level [repository state fetcher](Repository-State-Fetcher.md), and
the feed is one of its consumers. The producer runs no `git fetch` or
`git ls-remote` of its own: it records from the fetcher's model when the
fetcher reports that the remote of a declared repository changed, compares
the branches the workspace `track`s with its own `workspace_feed_refs`, and
reads newly reachable commits and the paths they change from the fetcher's
mirror
([Repository-State-Fetcher.md § Workspace feed commit producer](Repository-State-Fetcher.md#workspace-feed-commit-producer)).
What the feed records, its exactly-once guarantees and baselines did not
change. The multi-tenant credential and network rules below are the
fetcher's multi-tenant mode (`workspace-feed.fetch-allow` keeps its name),
the producer's cadence is `repository-fetcher.interval`, and the producer's
own `workspace-feed/` cache is retired: the server removes it when it starts
the producer. A server whose fetcher is off (`repository-fetcher.enabled =
false`) records no commits, since nothing else fetches.

**Merge commits.** A merge commit derives path events only from what the merge
itself changed: a path whose content in the merge differs from its content in
every parent (a conflict resolution, or an edit made in the merge). A path that
one parent already holds as merged is the change of a commit the merge brings
in, and that commit's own events carry it.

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
`ah_rest_server::workspace_feed::CommitProducer`. Its first pass over a repository
records the branch tips as a baseline and appends nothing. Later passes append
`commit` or `merge` for each newly reachable commit, then the events derived
from its paths: `issue.opened` and `issue.closed`, `milestone.status` and
`plan.executive_summary`, `glossary.entry` and `spec.added`. Each ref update ends with
`branch.created`, `branch.advanced` or `branch.deleted`. A force-push is a
`branch.advanced` with `forced` set. The producer reads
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
(Workspace-and-Execution-Profiles WA2b). As amended in RSF-M2 (_Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._): the producer starts with the server's repository
state fetcher, which fetches every repository of each enrolled workspace's
closure (the same planning, every branch); it records at once, then whenever
the fetcher reports a change to a declared repository's remote, and again
every `repository-fetcher.interval` (one minute on a server) and when those
notifications lagged; a server without a project materializer directory (a
multi-tenant one that is not configured with one) does not start it. It is
tenant-global and runs on the background login, as the fetcher does. A
multi-tenant server's fetcher fetches anonymous network URLs only (`https`,
`http` and `git`), never a local path or `file://`, and runs Git with only
those transports allowed.

A multi-tenant server never fetches a tenant's URL with its own credentials
(Hosted-Tenant-Isolation, "The server's own credentials"): a tenant naming a
private repository the server's account can read would otherwise receive its
history in their log. Every Git process of its fetcher, the producer's reads
of the fetcher's mirrors included (amended in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._), starts from an empty
environment that keeps only `PATH`, the locale, the TLS trust anchors and the
egress proxy, with `HOME` and `XDG_CONFIG_HOME` in a fresh, empty, private
directory removed after the operation that made it, `GIT_CONFIG_NOSYSTEM=1` and
`GIT_CONFIG_GLOBAL=/dev/null` (the transport allow-list still applied with
`-c` and `GIT_ALLOW_PROTOCOL`), `credential.helper` and `http.extraHeader`
reset, no netrc, no Kerberos ticket cache, no askpass program, no prompt
(`GIT_TERMINAL_PROMPT=0`) and no SSH agent. SSH URLs (`ssh://` and the
scp-like form) are refused: SSH always authenticates, so an anonymous SSH
fetch reaches nothing, and the server has no trusted host key to check a
tenant's host against; its SSH command is still pinned to offer no identity
and trust no host key, as a second wall. Such a server reaches public
repositories, and, as amended in RSF-M2 (_Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._),
a tenant's private HTTP(S) repository whose membership names a credential
reference the tenant's organization keeps in the server's repository
credential store: the fetcher fetches it with that secret alone, served to
the round's Git by a broker scoped to the repository's vetted URLs
([Repository-State-Fetcher.md § Credentials](Repository-State-Fetcher.md#credentials),
"Per-tenant credentials"). A repository that needs a credential it cannot
be served fails visibly: the producer logs it and reports it unreachable
with the fetcher's reason (Git's, naming the reference when there is one),
and records nothing for it. SSH repositories stay unreachable. Nor does a multi-tenant server lend a tenant its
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

## Delivery to a long-lived manager

A subscriber's checkpoint advances only when it acknowledges an event, so a
restart redelivers whatever was not acknowledged, and an intervention made in
response is deduplicated by event and recipient.

Delivering news one event at a time to a large-context session is the sparse-use
worst case for prompt caching: events arriving further apart than the cache
lifetime pay a full cache write each. Unread events are therefore delivered
together, as one turn, at most once per cache lifetime of the subscriber's
session. An event of a kind the [Manager's trigger table](Manager-Agent.md#triggers)
marks as immediate is delivered at once, together with every other unread event.

**The Manager's baseline.** _Approved 2026-12-19 by ZK (FM32 commit deltas)._ A
Manager whose sessions are forked from a proxy-fed baseline gets each event as
soon as it is recorded. The baseline's feed turns never reach the provider (the
LLM proxy answers them), so batching saves no cache write there. The fork pays
for the new items once, whenever it starts. The feed is the one source of the
Manager's commit deltas and of their order. The log's order is the order of
the Manager journal part's items, and every Manager of the workspace reads it
the same way, wherever it runs
([Manager-Agent.md → Commit deltas](Manager-Agent.md#commit-deltas)).
_Manager decision 2026-12-19, open to the operator's veto._ The Manager's tracked branches are each
repository's mainline and agentic mainline
([Manager-Agent.md → FM-AREQ41](Manager-Agent.md#fm-areq41-areqs-live-in-spec-files-the-ledger-scans-the-agentic-mainlines-and-the-active-branches)).

## Subscribers

- The [fleet manager](Manager-Agent.md#the-fleet-manager), one checkpoint per
  workspace it manages.
- An [ad-hoc oracle](Persistent-Agents.md#ad-hoc-instances) whose domain is a
  workspace's activity may be given a checkpoint of its own.

## Cross-references

- [Manager Agent → The fleet manager](Manager-Agent.md#the-fleet-manager)
- [Persistent Agents → Lifecycle](Persistent-Agents.md#lifecycle)
- [Workspace Repositories → Tracked branches](Workspace-Repositories.md#project-materializer-protocol)
- [Hosted Tenant Isolation](Hosted-Tenant-Isolation.md)
- [Repository State Fetcher](Repository-State-Fetcher.md)
- [Workspace Index](Workspace-Index.md): the current state of the same `issues/`
  files and spec cards, where this feed records their changes
- [Enabled Practices → EP17](../milestones/2026-10-06-Enabled-Practices.milestones.org)
