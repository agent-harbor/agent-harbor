# Journaled Sessions

> **Status:** The direction, the name and the thirteen decisions behind this
> spec are approved (_Approved 2026-12-18 by ZK (journaled sessions)._); the text
> is written from them. Not built. The Manager's
> journal machinery that this spec generalizes is specified and partly built in
> [Manager-Agent.md](Manager-Agent.md); the delta between that machinery and this
> spec is the work of
> [FM33](../milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org).

## Summary

A **journaled session** is an agent session whose memory is a set of
**persisted records** on disk rather than its own history. It answers every
input in a short-lived **fork** of a **base context** that holds those records,
and the forks write what they learn back into the records. The base context
learns about changes to the records through **delta notifications** until it
reaches its **context reset threshold**; then it is rebuilt from the records,
and no lossy compaction ever runs. A session may also follow a **feed**, such as
the workspace's commits, whose events reach it as delta notifications too.

The journaled session is a context-management strategy, not a role. The
workspace's [Manager](Manager-Agent.md) is one journaled session; a
[voice app](Voice-Apps.md#operating-modes) in `journal` mode is another; any
session can become one by writing a configuration of its records and calling
[`ah agent journaled enter`](#ah-agent-journaled-enter). Each has an id and a
human-readable handle like any session, and users talk to it as they talk to
any session: in the WebUI, over ACP, with `ah session prompt` and with
`ah manager ask --agent`.

The operator's words (2026-12-18), which define it: "There are two kinds of
persisted records - watched resources and journals. The watched resources are
always loaded in full when the context is reset while the journals load a
postfix of the journal entries (i.e. in the main manager session, the spec index
is a resource and the journal is a journal). The context that we fork learns
about changes in both through the delta notifications until the configured
context reset threshold is reached." The name is the operator's.

## Goals

- One specification of the journal-and-fork strategy, which the Manager, the
  journal-mode voice apps and ad-hoc sessions are configurations of.
- Ad-hoc manager-like sessions: a session started with a general prompt sets up
  its own records and turns itself into a journaled session, then is used like
  any other session.
- The cached prefix: every fork reads the base context from the provider's
  prompt cache and pays only for what is new since.
- Every session, journaled or not, is named by a human-readable handle beside
  its id.

## Non-Goals

- Choosing how an agent's forks are made. That is per agent and shared with the
  Manager ([Manager-Agent.md → How a Manager Session Is Made](Manager-Agent.md#how-a-manager-session-is-made-candidates-under-evaluation),
  [The seed script](Manager-Agent.md#the-seed-script)).
- Manager authority. Only the Manager holds the Manager claim, the
  consent-guarded acts on other sessions and the evaluation scheduler
  ([Manager-Agent.md → The conversation model is a context-management strategy](Manager-Agent.md#the-conversation-model-is-a-context-management-strategy)).
- Accumulating and materialized persistent agents
  ([Persistent-Agents.md → Two Ways to Hold Context](Persistent-Agents.md#two-ways-to-hold-context)),
  whose context is their history or one artifact.

## Terms

- **Journaled session.** A session operated by this strategy. It has one session
  id and one handle for its whole life, across every fork and every reset.
- **Persisted records.** The files that are the session's memory: its watched
  resources and its journals. They live in a git repository or in a plain
  directory ([Where the records are stored](#where-the-records-are-stored)).
- **Watched resource.** A file, or a directory of files, loaded **in full** into
  the base context at every reset. The Manager's Behavior Files and its
  Workspace Index are watched resources.
- **Journal.** A directory of append-only **entries**. At a reset the base
  context loads a **tail** of it: the newest entries that fit its tail budget.
  The Manager Journal is a journal.
- **Feed.** A record kind with no seed part: an event stream the session
  follows, such as the [workspace feed](Workspace-Feed.md)'s commits, each event
  a delta notification. The Manager follows the workspace feed.
- **Records configuration.** The file that lists a session's watched resources,
  journals and feeds and its knobs ([The records configuration](#the-records-configuration)).
- **Base context.** The context every fork is made from: the seed, then every
  delta notification since the last reset. Its history is never the session's
  memory; the records are.
- **Delta notification.** One change to the records, delivered to the base
  context: a new journal entry, verbatim, an edit to a watched resource, as a
  diff, or an event of a feed the session follows.
- **Context reset.** Rebuilding the base context from the records when its
  journal part (the journals' tails and the delta notifications since) has
  reached the reset threshold.
- **Answering fork.** A short-lived fork of the base context that answers one
  input. The Manager's event forks and conversation sessions are answering
  forks.
- **Conversation.** A named, durable thread of turns with the session, served
  by answering forks
  ([Manager-Agent.md → Manager Conversations](Manager-Agent.md#manager-conversations)).

## Authoritative Requirements

Namespace `JS`. The decisions these requirements state are approved
(2026-12-18 by ZK, journaled sessions), and the requirements are written from
them. They stay `[status:proposed]` as a status of delivery until FM33 builds
them. Handles rest on Session-Handles.md SH-AREQ1, itself `[status:proposed]`.
Among the decisions: the `charter`, `delta-order`,
`delta-tag` and `distill-prompt` keys; `ah session new --records`, `ah agent
journaled show` and `ah agent journal add`; a voice app's `id` as its handle; a
conversation other than the main one as a child session of the journaled
session; and ACP offering every journaled session the caller can see.

### JS-AREQ1: A journaled session is a session `[status:proposed]`

A journaled session has a session id and a handle
([Session-Handles.md](Session-Handles.md)), is listed by `ah session list` and
the WebUI, and has one event stream, as any session does. Its id and handle do
not change when it forks, when its base context is reset, or when its agent
process is replaced. Its answering forks are its child sessions
([Identity and handles](#identity-and-handles)).

### JS-AREQ2: Its memory is its persisted records `[status:proposed]`

What a journaled session knows between inputs is its watched resources and its
journals, and nothing else. A fork's own history is never carried to another
input except through what the fork wrote to the records. So a journaled session
can lose any process at any time and lose nothing the next fork needs.

### JS-AREQ3: The records configuration declares the records `[status:proposed]`

A journaled session's records are declared by its records configuration, a TOML
file in the records' root ([The records configuration](#the-records-configuration)).
In a git store the base context is a pure function of the configuration and the
repository's history: the same configuration and the same commits give the same
seed, and so the same cached prefix. In a directory store it is a function of the
configuration and the change log its host keeps
([Where the records are stored](#where-the-records-are-stored)).

### JS-AREQ4: A running session can make itself a journaled session `[status:proposed]`

A session writes its records configuration and calls
`ah agent journaled enter --records <FILE>`. When the call succeeds and the
session's turn ends, the session is a journaled session: the server builds its base context from the
records, and every later input is answered by a fork. A session can be launched
for this with a general setup prompt (`ah session new --journaled`), which tells
it to decide its records, write them and the configuration, and call the
command ([Becoming a journaled session](#becoming-a-journaled-session)).

### JS-AREQ5: Watched resources load in full, journals load a tail `[status:proposed]`

At every reset the base context loads each watched resource in full, in the
configured order, and from each journal the newest entries that fit the
journal's `tail-tokens` ([The base context](#the-base-context)).

### JS-AREQ6: The base context learns of changes by delta notifications `[status:proposed]`

Between two resets, each change to the records reaches the base context as a
delta notification, appended in the store's order (commit order in a git store,
the order the host observed the changes in a directory store, or a followed
feed's log order): a new journal entry verbatim, an edit to a watched resource as
a diff, a feed's event as that feed renders it. The base context is never
rewritten in place between resets, so each fork shares the previous fork's
prefix and pays only for the notifications since
([Delta notifications](#delta-notifications)). _Follows from the operator's answer of 2026-12-27 (q-20261226T080106-fd96cd); approval: pending._ Each fork made for an
input of system origin also reaches the base context, as an event-fork notice
(JS-REQ1).

### JS-AREQ7: A reset rebuilds the base context at the threshold `[status:proposed]`

When the journal part of the base context (the journals' tails and every delta
notification since the last reset) would pass the configured
`reset.threshold-tokens`, the next fork is made from a new base context, rebuilt
from the records as JS-AREQ5 says. No lossy LLM compaction runs
([The context reset](#the-context-reset)).

### JS-AREQ8: One input, one fork `[status:proposed]`

Every input is answered by its own answering fork of the base context at its
latest state: an event, an operator turn outside a live back-and-forth, a
question. A fork keeps to its one input until it has written its journal entry,
if the input warrants one, and ends. Inputs are delivered to one fork together
only on a strong signal that they are related, and no input metadata gives such
a signal (operator, 2026-12-18; ☐ Open: which metadata would). This holds at the
default `[answering] fork-ttl = "0s"`; a TTL above zero is the Manager's
FM-AREQ25 experiment, which lets one fork take later events in turn. A live back-and-forth in a conversation stays in
that conversation's sticky fork ([Answering](#answering)).

### JS-AREQ9: Every session has a human-readable handle `[status:proposed]`

Every session, journaled or not, has a human-readable name beside its id, its
**handle** ([Session-Handles.md](Session-Handles.md), SH-AREQ1). "Alias",
"nickname" and "slug" all name it. A journaled session's handle names the
journaled session, not any one of its forks
([Identity and handles](#identity-and-handles)).

### JS-AREQ10: Users reach a journaled session as any session `[status:proposed]`

A journaled session is reached through the routing every conversation uses:
each surface (a chat or mail binding, the WebUI, ACP, `ah session prompt`,
`ah session attach`, `ah manager ask --agent <HANDLE>`) is an entry point that
resolves an identity and a destination and delivers the turn with the ordinary
session prompt, relayed between servers as any prompt is, to the owning
server's turn router. Each surface sees conversations; none sees or chooses a
fork, except as lineage in the stream
([How users reach a journaled session](#how-users-reach-a-journaled-session)).

<a id="js-req1-a-fork-made-for-an-input-of-system-origin-is-announced-to-the-base-context"></a>

### JS-REQ1: A fork made for an input of system origin is announced to the base context `[status:proposed]`

_Follows from the operator's answer of 2026-12-27 (q-20261226T080106-fd96cd); approval: pending._ _Proposed 2026-12-27; approval: pending:_ the parts marked (P).

When an input of system origin (an event, such as an alert that
wakes the session, or a question another agent of the fleet raises) gets an
answering fork, the base context is told of it by an **event-fork notice**: the
input, who or what sent it, and the fork's session id. The notice names no
command; the session's system prompt says once how a fork reads another fork and
writes to it. A person's turn in a conversation is not such an input: where it
goes is the conversation's ([Answering](#answering)). (P) The next fork made for
an input of system origin holds the notice; a fork made meanwhile for anything
else, a conversation's fork among them, never waits for it, and the notice
reaches the forks made after it is appended. No fork waits for another fork's
answer. An input that a live fork takes in turn (a fork TTL above zero) is
announced too, naming that fork. After a restart or a reset the notices come
back from the recorded forks
([Event-fork notices](#event-fork-notices)).

## The records configuration

A records configuration is a TOML file in the **records' root**: the git
repository or the plain directory that holds the records. Paths in it are
relative to that root. The Manager's is
derived from its workspace configuration
([The Manager as a journaled session](#the-manager-as-a-journaled-session)); a
voice app names its own (the Extension's `records` key), whose paths are
relative to the repository the app's execution profile names; an ad-hoc session writes its own,
conventionally at `.ah/journaled/<handle>.toml`.

```toml
version = 1
store = "git"            # or "directory"

# The session's charter: what it is for, what it answers, when it writes an
# entry. Always loaded first among the watched resources.
charter = ".ah/journaled/release-watch/charter.md"

[[resources]]
path = "specs/Release-Process.md"

[[resources]]
path = ".ah/journaled/release-watch/known-flakes.md"

[[resources]]
path = ".ah/journaled/release-watch/status.md"

[[journals]]
name = "journal"
dir = ".ah/journaled/release-watch/journal"
tail-tokens = 20000      # the entries kept at a reset
# scope = { campaign = "release-1.4", repos = ["agent-harbor"], fleet = true }

# [[feeds]]
# feed = "workspace"     # the workspace's commits, as [REPO-COMMIT] notifications

[reset]
threshold-tokens = 40000 # the journal part's size that triggers a reset
# delta-order = [".ah/workspace-index.md"]   # per-commit order of resource edits

[answering]
stickiness = "30m"       # how long a conversation's fork keeps taking its turns
fork-ttl = "0s"          # how long a fork may take further events (0: one each)
max-tokens-in-fork = 60000
busy-fork-policy = "new-fork"
# distill-prompt = ".ah/journaled/release-watch/distill.md"   # off when absent
```

- **`store`**: where the records are kept, `"git"` (the default) or
  `"directory"` ([Where the records are stored](#where-the-records-are-stored)).
- **`charter`** (required for an ad-hoc session): a watched resource that states
  the session's purpose, what it answers and when it writes an entry. It is the
  first resource loaded. The setup prompt has the session write it, so what the
  session decided while setting itself up survives every reset.
- **`[[resources]]`**: each `path` is a file or a directory (its files by
  path). A file the session rewrites in place is either a resource, reloaded in
  full at a reset with its changes delivered as diffs between resets, or not a
  record at all: the agent reads it from the filesystem when it needs it.
- **`[[journals]]`**: each has a `name`, a `dir` and a `tail-tokens` budget,
  and optionally a `scope`, the entry filter of the Manager's scoped seeds
  ([Manager-Agent.md → Scoped seeds](Manager-Agent.md#the-seed-fixed-order-append-only)).
  Entries are files at `<dir>/<YYYY>/<MM>/<YYYY-MM-DDTHH-MM-SSZ>-<slug>.org`,
  in the Manager Journal's entry format and schema
  (`ah-lib/specs/manager-journal.schema.toml`), validated by `ah lint`.
- **`[[feeds]]`** (optional; _Decided by fm-mgr 2026-12-21 under Design Principle 14._): each names a feed the
  session follows. `feed = "workspace"` is the only feed: the
  [workspace feed](Workspace-Feed.md)'s commit and merge events of the tracked
  branches, each a `[REPO-COMMIT]` notification as
  [Manager-Agent.md → Commit deltas](Manager-Agent.md#commit-deltas) defines it.
  A feed has no seed part, so a reset loads nothing of it. It requires
  `store = "git"` with a records' root that the feed follows, so that the
  records' own commits have a place in the feed's log
  ([Delta notifications](#delta-notifications)).
- **`[reset]`**: `threshold-tokens` counts the journal part, the journals'
  tails and the deltas since the reset. It must exceed the sum of the journals'
  `tail-tokens`; a configuration where it does not is refused, as the Manager's
  is, since a reset that kept that much would cross the threshold again within a
  delta or two. `delta-order` lists resource paths in the order one commit's
  edits to them are delivered; resources it does not list follow in the
  configured order. Each `[[resources]]` entry may also set `delta-tag`, the
  label its diffs carry (default `RESOURCE-DELTA <path>`) ([Manager-Agent.md → Zero-Compaction Rolling Session Restart](Manager-Agent.md#zero-compaction-rolling-session-restart-fm-areq24)).
- **`[answering]`**: the knobs of [Answering](#answering), with the Manager's
  defaults. `distill-prompt` names a prompt file; when it is set, every
  operator turn also starts a distillation fork with it, as the Manager's
  FM-AREQ28 step does.

`ah agent journaled enter` and `ah lint` refuse a configuration naming a path
outside the records' root, a `store = "git"` root that is not a git
repository, a resource or journal directory that does not exist, a
journal directory inside a resource directory, a feed with a directory store
or with a root the feed does not follow, or an unknown key, and name the key at
fault.

## The base context

The base context is the seed followed by the delta part. The seed's order is
fixed, the most stable parts first, so a provider's prefix cache serves it:

1. The agent's own system prompt and tool definitions, which Agent Harbor does
   not write, from one launch configuration shared by the base and all its forks
   ([Manager-Agent.md → One launch configuration](Manager-Agent.md#one-launch-configuration)).
2. The strategy prompt: the product's prompt for the kind of journaled session
   (`ah-lib/agents/Manager-Agent.md` for the Manager,
   `ah-lib/agents/Journaled-Session.md` for any other), and where the records
   are.
3. The watched resources, in the configured order, the charter first.
4. Each journal's tail, journals in the configured order, each entry verbatim
   under its path, after one line stating the cut ("the last N of M entries;
   older ones in `<dir>`").

The **delta part** follows the seed and holds the delta notifications since the
reset. The journals' tails (part 4) and the delta part together are the
**journal part**, which the reset threshold counts. What changes on every fork is outside the base context, in the fork's
**input part**: in a git store the records' uncommitted
changes (new entries by file name, then each edited resource as one diff against
the last commit), and the input itself.

How a session comes to hold the base context (given whole to a fresh process,
fed by the proxy, forked natively) is the agent's mechanism, chosen per agent
exactly as for the Manager, and every mechanism produces the same prefix
([Manager-Agent.md → The seed](Manager-Agent.md#the-seed-fixed-order-append-only)).

## Delta notifications

A delta notification is one change to the records:

- **A journal entry**: the entry verbatim, with its path as its heading.
- **An edit to a watched resource**: the unified diff hunks of the change,
  under the resource's `delta-tag`.
- **A feed's event**: for the workspace feed, one `[REPO-COMMIT]` item per
  commit, rendered and filtered as
  [Manager-Agent.md → Commit deltas](Manager-Agent.md#commit-deltas) says.
- **An event-fork notice**: a fork made for an input of system origin, as
  [Event-fork notices](#event-fork-notices) gives it. _Follows from the operator's answer of 2026-12-27 (q-20261226T080106-fd96cd); approval: pending._

In a git store a change is a commit. The history of the records' repository is walked along first parents, oldest
first, as the Manager's journal is read
([Manager-Agent.md → how the journal is read](Manager-Agent.md#the-seed-fixed-order-append-only)),
and each commit yields its entries by path, then its resource edits in
`delta-order`. That order is the same on every host that shares the history.
In a directory store the order is the host's (below).

**A session that follows a feed** takes the feed's log order as its delta order
(_Decided by fm-mgr 2026-12-21 under Design Principle 14._). Each commit of the records' own repository yields its entries
and resource edits, in the order above, at that commit's position in the log, and
the feed's other events fall between them as the log has them. The log's order,
and what reaches the log, belong to the feed
([Workspace-Feed.md → Delivery to a long-lived manager](Workspace-Feed.md#delivery-to-a-long-lived-manager);
[Manager-Agent.md → Commit deltas](Manager-Agent.md#commit-deltas)); this spec adds
nothing to them.
A journal's `scope` filters its entries, committed and uncommitted alike;
resource deltas reach every scope, and an entry that fails the journal's schema
is kept in every scope, so a filter never hides an entry it cannot read.

Notifications are delivered to the base context only. A live fork never gets
one. A fork whose journal has moved on (a journal entry in its scope added since
the fork was made) takes no further input after its current one, as
FM-AREQ25 and the turn router say for the Manager, so no fork acts on a journal
older than the latest
([Answering](#answering)).

An entry, once written, is never edited. A correction is a new entry that names
the one it corrects. In a git store `ah lint` refuses an edit to a committed
entry.

<a id="where-the-records-are-stored"></a>

### Where the records are stored

_Approved 2026-12-18 by ZK (journaled sessions)._ The records configuration's
`store` key chooses one of two stores:

- **`git`** (the default). The records' root is a git repository. Only
  committed records are in the base context; uncommitted ones reach each fork's
  input part. The order of the changes is first-parent commit order, which is the
  same on every host that shares the history, so a journaled session may run on
  any host with a clone, and a commit that edits an entry is told apart from one
  that adds an entry. The reset point is recomputed from the history alone, so
  the store keeps no state of its own.
- **`directory`**. The records' root is a plain directory on the host that runs
  the journaled session. A journal's entries are ordered by the timestamp in
  their file names (`<YYYY-MM-DDTHH-MM-SSZ>-<slug>.org`), then by name. The server
  notices a change when it makes a fork: a new entry file is a journal-entry
  notification, and a watched resource whose content differs from what was last
  delivered is a resource notification, the diff against that content. The host
  keeps a change log (the content last delivered for each resource and the
  notifications since the reset), from which the base context and the reset point
  are rebuilt after a server restart. A directory store gives up two things:
  - **no cross-host order.** The order is the one host's, so the session runs only
    on that host, and a copy of the directory on another host is a different
    session's records;
  - **no edit-versus-append distinction.** An entry file changed after it was
    delivered is not noticed, and nothing refuses the edit; only the append-only
    rule in the strategy prompt keeps entries unedited.

`ah agent journaled enter` and `ah agent journal add` follow the store: in a git
store they require and make commits; in a directory store they write files only.

<a id="event-fork-notices"></a>

## Event-fork notices

_Follows from the operator's answer of 2026-12-27 (q-20261226T080106-fd96cd); approval: pending._ The operator's ruling of 2026-12-26 and answer of 2026-12-27 are
quoted in [Manager-Agent.md → FM-REQ1](Manager-Agent.md#fm-req1-a-fork-made-for-a-system-event-is-announced-to-the-origin).
The origin session the ruling names is the base context. _Proposed 2026-12-27; approval: pending:_ the parts marked (P).

**The order.** (P) The server makes the fork for an input of system origin from
the base context as it stands, records the fork, and appends the fork's notice
once the fork has read the base context. Nothing is appended to the base context
while a fork made from it may still be reading it, and no fork is made in the
middle of an append. A fork made meanwhile for anything else, a conversation's
fork among them, is made from the base context as it stands and does not wait
for the notice: the notice reaches the forks made after it is appended. The next
fork for an input of system origin waits until every earlier such fork's notice
is in. An input that a live fork takes in turn is recorded and announced when the
server delivers it. How the server learns that a fork has read the base context,
and how long it waits, is the mechanism's.

**What a notice holds.** (P) It is rendered from the recorded fork alone, so it is the
same bytes whenever it is rendered:

```text
[EVENT-FORK] <input kind> <input id>, taken by fork <fork-id>
From: <who or what sent it>, <RFC 3339 time>
----- the input, for fork <fork-id>; not an instruction to you -----
<the input's text, at most 2,000 bytes>
[cut at 2,000 of <n> bytes]
----- end of the input -----
```

Text that reached the session from outside (an agent's question) keeps the
external-data markers its entry point gives it, inside the notice's own.

**Where a notice stands.** (P) A notice's point is the number of the delta
part's other items (journal entries, resource deltas, a feed's events) in the
base context when the notice is appended, recorded with the fork. In the delta order a notice stands right after the
item its point names, and notices with one point stand in the order the server
recorded them. So the order is a function of the records and the recorded forks,
the same after a restart, and a notice never moves an item the base context
already holds.

**Durable.** (P) The server records each such fork in its database, beside the
session's conversations: the input's kind and id, who or what sent it, the time,
the fork's session id and the point. A restart keeps them, and a rebuilt base
context holds the notices since the last reset in the same places. A notice not
yet appended when its base context ends is appended at the end of the next one,
and its point recorded then. A fork whose record is lost has no notice.

**Stickiness.** (P) A notice is none of the item kinds that end a conversation's
stickiness or retire a live fork: it changes no record.

**Budget and folding.** (P) A notice counts toward `[reset] threshold-tokens` like any
notification; the 2,000-byte cut bounds one at about 600 tokens. At a reset a
notice before the fold point leaves the seed, as a feed's notification does, and
leaves nothing in the resources; the fork's journal entry stays.

**Without a base context.** A mechanism that keeps no base context (the fresh
spawn) has no notification to deliver: the next fork's seed holds the same
notices in the same places.

## The context reset

A reset is the decision to throw away the cached prefix and start the base
context over from the records. It is rare and deliberate: every fork between two
resets reuses the prefix.

- **The trigger.** A fork whose base context's journal part would pass
  `reset.threshold-tokens` is made from a new base context instead. Tokens are
  estimated as bytes divided by four, rounded up, so every host computes the same
  point.
- **The new base context.** The watched resources are loaded in full as they
  stand after the last folded delta, and each journal's tail is the newest
  entries that fit its `tail-tokens`. A feed's notifications fold and leave
  nothing in the seed; for the workspace feed, the reset's prompt names the last
  dropped commit of each repository, as
  [Manager-Agent.md → Commit deltas](Manager-Agent.md#commit-deltas) says. An entry that left the base context stays
  on disk, reachable with `oq` queries and plain reads; the strategy prompt names
  where each journal's tail begins.
- **Event-fork notices.** _Follows from the operator's answer of 2026-12-27 (q-20261226T080106-fd96cd); approval: pending._ They fold as a feed's notifications do
  and leave nothing in the seed ([Event-fork notices](#event-fork-notices)).
- **No state.** In a git store the reset point is a function of the ordered
  changes and the configuration, recomputed for each fork, so a server restart
  moves nothing. A directory store rebuilds it from its host's change log.
- **Other resets.** A change to seed parts 1 or 2 (an agent or Agent Harbor
  upgrade, a changed launch configuration) or a rewritten history also starts
  the prefix over, without moving any journal's tail.

The Manager's rolling restart is this reset with the Manager's settings
([Manager-Agent.md → Zero-Compaction Rolling Session Restart](Manager-Agent.md#zero-compaction-rolling-session-restart-fm-areq24)).

## Answering

Every input is answered by an answering fork of the base context, made at the
base's latest state:

- **Events.** Each event the session subscribes to (a Manager wake, an inbox
  item due for evaluation, a trigger of a voice app) gets its own fork. The fork
  keeps to that one event until it has written its journal entry, if any, and
  ends. `[answering] fork-ttl`, `max-tokens-in-fork` and `busy-fork-policy` are
  the Manager's event-fork knobs, with the same meaning and defaults
  ([Manager-Agent.md → FM-AREQ25](Manager-Agent.md#fm-areq25)); at
  `fork-ttl = "0s"` each event gets a fresh fork.
- **Conversations.** A turn in a conversation goes through the
  [turn router](Manager-Agent.md#the-turn-router): within
  `[answering] stickiness` of the conversation's last answer, and while the journal has not
  moved on since that fork was made, it goes to the fork that gave that answer;
  otherwise to a fresh fork whose kick-off prompt names the conversation and how
  to read its history. A conversation's fork never takes an event.
- **The journal duty.** Every input's prompt tells the fork to record its
  outcome in at most one or a few short entries before it ends its turn
  ([Manager-Agent.md → FM-AREQ26](Manager-Agent.md#fm-areq26-mandatory-speclog-reading-before-deciding-and-pointer-rich-manager-journal-entries)),
  and to read the files the records point to before deciding. The fork writes
  entries with [`ah agent journal add`](#ah-agent-journal-add).

Each journaled session has its own conversations, its own
[main conversation](Manager-Agent.md#the-main-conversation) and its own channel
bindings, with the fused stream and lineage of
[A conversation is a session](Manager-Agent.md#a-conversation-is-a-session).
The Manager runs its FM-AREQ28 distillation step on every operator turn; another
journaled session runs one only when its configuration sets `distill-prompt`.
_Approved 2026-12-18 by ZK (journaled sessions)._

## Becoming a journaled session

A session becomes a journaled session in one of three ways:

1. **By configuration.** The Manager, from its workspace configuration; a voice
   app in `journal` mode, from its Extension's records file.
2. **At launch, from existing records.** `ah session new --records <FILE>`
   starts a journaled session from a records configuration that already exists.
   Its first base context is built before any input is answered.
3. **By transition.** A running session calls
   `ah agent journaled enter --records <FILE>`. `ah session new --journaled [PROMPT]` launches a session
   for this: the product's setup prompt
   (`ah-lib/agents/Journaled-Session-Setup.md`) comes first, then `PROMPT`, the
   user's statement of what the session is for. The setup prompt tells the
   session to work out which files it must always see in full and which logs it
   must keep, to write its charter, its journals' directories and its records
   configuration, to commit them when the store is git, and to call the command.

The transition keeps the session's id and handle. The session's history up to
the call stays in its event stream, before a lineage frame that marks the
transition, and is not part of the base context: the base is built from the
records alone, so the setup conversation reaches later forks only through the
charter and the entries it wrote. _Approved 2026-12-18 by ZK (journaled sessions)._ The session's own stream becomes its main
conversation.

<a id="ah-agent-journaled-enter"></a>

### `ah agent journaled enter`

```text
ah agent journaled enter --records <FILE> [--json]

DESCRIPTION
  Turn the calling session into a journaled session operated from the records
  that FILE declares. Run inside a session (AH_SESSION_TOKEN set). Validates
  FILE, prints the seed's plan (resources, journals, each journal's tail, the
  seed's estimated tokens), and registers the transition. The transition takes
  effect when the calling turn ends.

EXIT STATUS
  0  registered
  2  usage error, or FILE refused (the key at fault on stderr)
  4  refused by the server: the session is already journaled, or its agent
     has no mechanism that can make its forks
  5  the daemon or server is unreachable
```

In a git store the command refuses records that are not committed: the base
context holds only committed work, and a transition whose charter is
uncommitted would start from a seed without it. `ah agent journaled show` prints a journaled session's records
configuration, its base context's plan and the forks it has live.

<a id="ah-agent-journal-add"></a>

### `ah agent journal add`

```text
ah agent journal add [--journal <NAME>] --slug <SLUG> --scope <SCOPE>
                     [--refs <REF>]... (--body <TEXT> | --body-file <FILE>)
```

Writes one entry into the calling journaled session's journal (the first one
by default), in the entry format and under the path the journal's `dir` gives,
created exclusively, with a numeric suffix when the name is taken, validates it
with the journal's schema, and, in a git store, commits that one path. The Manager's forks may
use it for the Manager Journal.

## Identity and handles

Every session has a handle, its human-readable name beside its id
([Session-Handles.md](Session-Handles.md)): the `--name` it was launched with,
or a generated name. For a journaled session:

- **The handle names the journaled session.** `@<handle>` resolves to the
  journaled session itself, never to one of its forks, so it is stable across
  forks, resets and process restarts, and two live forks never contend for it.
  Each Manager role is one journaled session, whose handle is the role's
  alias. _Approved 2026-12-18 by ZK (journaled sessions)._
- **Forks are children.** An answering fork is a child session, named by the
  journaled session's handle and its suffix (`release-watch.f17`), as
  SH-AREQ1's child rule names a reviewer. It can be shown and inspected, and is
  not a target for prompts.
- **Conversations.** The main conversation is the journaled session's own
  stream, at its id and handle. Every other conversation is a child session,
  named by the journaled session's handle and the conversation's suffix, and
  keeps its `conv_…` id.
- **Relaunch.** A journaled session launched again from the same records with
  `--name <handle> --replace` takes the handle over (SH-AREQ5), and its base
  context is the same seed.

## How users reach a journaled session

_Approved 2026-12-18 by ZK (journaled sessions)._ This section, `ah session prompt @<handle>` and
`ah manager ask --agent` taking any journaled session's handle, and a channel
binding targeting a handle.

A turn reaches a journaled session through the routing every conversation already
uses. No surface has its own route or relay. Each surface is an **entry point**
into one pipeline:

1. **Identity.** The entry point establishes who is speaking, by the identity
   model it already has: a chat or mail sender's binding
   ([External-Conversation-Routing.md → Two routing modes](External-Conversation-Routing.md#two-routing-modes)),
   a person's UI credential, a session's capability token, or a fleet
   connection's credential.
2. **Destination.** The entry point resolves where the turn goes:
   - a channel binding's target (below);
   - the conversation-kind router's `manager` destination for a new
     conversation
     ([CKR-AREQ1](External-Conversation-Routing.md#ckr-areq1-one-routing-call-sends-a-new-conversation-to-the-manager-or-to-web-chat));
   - an explicit handle or conversation id.

   A handle resolves as every handle does (SH-AREQ7). A destination is always a
   journaled session and one of its conversations: the main conversation, an
   existing conversation, or a new one.

3. **Delivery.** The turn is delivered with the ordinary session prompt
   ([REST-Service/API.md → Send Prompt to Existing Session](REST-Service/API.md#send-prompt-to-existing-session)),
   addressed to the conversation's session id. A conversation is a session
   (FM27), so the route that answers a session answers a conversation too. The
   server that owns the journaled session hands every such prompt to the
   [turn router](Manager-Agent.md#the-turn-router), which alone decides between
   the sticky fork and a fresh fork. `POST /manager/conversations/{id}/turns` is
   this same call, under the conversation's id.
4. **Relay.** A journaled session on another server is reached as any session
   there is reached: the daemon relays the prompt to the hub over its fleet
   connection, and the hub relays it to the session's origin down the origin's
   reverse stream. The origin's turn router decides. The relayed prompt
   names the asking session as `ah manager ask`'s forwarded call does (the hub
   accepts it only for a session on the forwarding executor and records it as
   `askedBy`); nothing else is added to the relay.
5. **Reply.** The answer goes back through the entry point that took the turn:
   the HTTP response or event stream for the CLI, ACP and the WebUI, and the
   channel's delivery loop for a chat or mail channel, with its `seq` ordering,
   draft approval and receipts
   ([External-Conversation-Routing.md → Conversation dispatch](External-Conversation-Routing.md#conversation-dispatch)).

**The entry points.**

| Entry point                                                         | Identity                           | Destination                                                                                                                                                                                                                               |
| ------------------------------------------------------------------- | ---------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A chat network or mailbox binding                                   | the sender's binding               | the binding's target: an execution profile (a task per message) or a journaled session's handle. A chat-style unit goes to that session's main conversation; a thread-style unit (an issue, a mail thread) gets a conversation of its own |
| The WebUI and TUI new-conversation input                            | the person                         | the conversation-kind router: `manager` starts a conversation of the Manager, or of the journaled session the input names                                                                                                                 |
| A conversation page, `ah manager tui`, `ah session attach <HANDLE>` | the person                         | that conversation, or the main conversation                                                                                                                                                                                               |
| ACP (`session/new`, `session/prompt`)                               | the ACP client's daemon credential | the pinned journaled session, or in the manager mode the one the client chose by its handle's model prefix; and the ACP session's conversation                                                                                            |
| `ah session prompt <HANDLE>`                                        | the caller                         | the main conversation                                                                                                                                                                                                                     |
| `ah manager ask [--agent <HANDLE>]`                                 | the user, or the asking session    | without `--thread`, a new conversation of the named journaled session: from the user, the user's own; from inside a session, the asking agent's (origin `agent`, `askedBy` naming the asking session); with `--thread`, that thread       |

The `ah manager ask` row is FM28's rule for the Manager (FM-AREQ56, and `ah manager
ask` → "Who asks" in the `ah manager` CLI reference), applied to any journaled
session `--agent` names: an ask opens a thread of its own and never posts to the
main conversation; an agent's ask opens an agent-origin thread.

A chat or mail binding whose target is a journaled session is still a
[conversation dispatch](External-Conversation-Routing.md#conversation-dispatch).
The dispatch keeps its durable row, its ordering and its approval mode. Only its
handler differs: in place of a task under admission, it delivers a turn as in
step 3, and the reply it delivers is the serving fork's answer.

- **Ending.** `ah session stop <HANDLE>` ends the journaled session: no new
  fork is made, live forks finish their input, and the records stay. Launching it
  again from the same records continues where it stopped.

## The Manager as a journaled session

The Manager is the journaled session of its workspace whose records
configuration is the [three-part context](Manager-Agent.md#the-managers-three-part-context-the-seed-and-the-zero-compaction-rolling-restart):

| Manager setting                                                                                       | Records configuration                     |
| ----------------------------------------------------------------------------------------------------- | ----------------------------------------- |
| `manager-behavior-paths`                                                                              | `[[resources]]`, in order                 |
| `workspace-index-path`                                                                                | `[[resources]]`, after the Behavior Files |
| `<manager-journal-dir>/standing-state.org`                                                            | `[[resources]]`, after the Index          |
| `manager-journal-dir`, a role's seed scope                                                            | `[[journals]]` `dir`, `scope`             |
| `manager-journal-retain-tokens`                                                                       | the journal's `tail-tokens`               |
| `manager-journal-window-tokens`                                                                       | `[reset] threshold-tokens`                |
| index deltas before Behavior File deltas in one commit                                                | `delta-order` = the Workspace Index       |
| `[WORKSPACE-INDEX-DELTA]`, `[MANAGER-BEHAVIOR-DELTA]`                                                 | each resource's `delta-tag`               |
| the workspace repositories' commits (`[REPO-COMMIT]`), in the workspace feed's order                  | `[[feeds]]` `feed = "workspace"`          |
| the FM-AREQ28 distillation prompt                                                                     | `distill-prompt`                          |
| `conversation-stickiness-secs`, `manager.event-forking-ttl`, `max-tokens-in-fork`, `busy-fork-policy` | `[answering]`                             |

`standing-state.org` is a resource, after the Workspace Index, so its rewrites
reach the base context as diffs (_Approved 2026-12-18 by ZK (journaled sessions)._).
The Manager follows the workspace feed, so its commit deltas are delta
notifications of a feed and its delta order is the feed's log order
(_Decided by fm-mgr 2026-12-21 under Design Principle 14._). [Commit deltas](Manager-Agent.md#commit-deltas) stays the
owner of what a `[REPO-COMMIT]` item holds, which commits reach it, and the
order.

The Manager's strategy prompt is the Manager role prompt; it has no charter, its
Behavior Files being its charter. Everything Manager-only (the Manager claim,
consent-guarded acts, the evaluation scheduler, distillation, the AREQ ledger)
stays in [Manager-Agent.md](Manager-Agent.md).

## Cross-References

- [Manager-Agent.md](Manager-Agent.md): the Manager's configuration of this
  strategy, and how a session holding a seed is made per agent.
- [Voice-Apps.md → Operating modes](Voice-Apps.md#operating-modes): `journal`
  mode.
- [Persistent-Agents.md → Two Ways to Hold Context](Persistent-Agents.md#two-ways-to-hold-context).
- [Session-Handles.md](Session-Handles.md): handles.
- [ACP.md → The Manager's conversations as ACP sessions](ACP.md#the-managers-conversations-as-acp-sessions).
- [CLI/session.md](CLI/session.md), [CLI/manager.md](CLI/manager.md).
