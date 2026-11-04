<!--
SPDX-FileCopyrightText: 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Fleet Monitoring (`ah agent monitor` over many sessions)

> **Status:** Draft, awaiting operator approval (revised 2026-11-04 with the
> operator's decisions of that date). Nothing here is implemented. No person has
> approved it, so every requirement is `[status:proposed]`. Requirements the
> operator stated are labelled with the date. Everything labelled _author
> proposal_ (numbers, names, edge cases) is listed in § Open Decisions for the
> operator to confirm or change.

## Summary

[Agent-Notification-Channel.md](Agent-Notification-Channel.md) gives one agent
the events of **one** session queue on **one** executor. A manager that has
launched dozens of sessions on many executors needs one stream that says _which
of my sessions needs something now, and what_, whichever executor it runs on, that
survives restarts and outages, and that starts with one command nobody had to
configure.

This spec adds that without a second system:

- **Scope.** `ah agent monitor` selects _many_ sessions with the selector flags
  `ah session list` and `ah inbox` share. Run with no flags inside an Agent
  Harbor session it streams the session's own queue **and** the sessions it
  launched, transitively. Only properties the substrate records mechanically are
  used for selection; agents are never asked to label anything.
- **Attention.** Every session has an `attention` state: the substrate's answer to
  "does this need someone, and what kind of reply". Events are the edges; a
  snapshot is the level.
- **Transport.** Federated hubs are stars: every executor's daemon holds one
  outbound connection to the central hub, and information flows both ways over
  it. Each daemon keeps per-session queues as the source of truth and relays
  everything to the hub through a durable outbox. The reader's daemon merges its
  local sessions with the hub feed and stores the reader's position, so a
  restarted reader resumes by running the same command.
- **Tokens.** The default output is the most token-efficient form, a plain-text
  line; bursts of the same fault across sessions fold into one line.
- **Acting.** Every line carries a session id that works on any executor and a
  `follow_up` command. Modal menus are answered through a daemon-verified path
  that fails closed and tells the agent what changed.

It reuses the per-session queue, ids, retraction and supersession of the channel
spec, the inbox's `--launched-by`, the inbox's answering timeline, and
`ah session status|prompt|show|logs|attach`.

## Evidence this addresses

Managers learn what sessions need by reading terminal panes on a timer. A pane
outlives the work it shows, a dim suggested prompt reads as typed input, and a
modal menu cannot be answered through a text channel. The needs managers act on:
a question, approval or menu; a provider or proxy error (proxy tunnel failure,
usage limit, logged-out account); a turn that ended with the session waiting;
crashed or exited; stalled; dead sub-agents or background runs; an executor
problem (disk full, daemon down, the process hosting a session's terminal gone).
The hub's session list carries `awaiting_input`, `awaiting_input_source` and the
executor but omits sessions and leaves `task` and workspace empty; that is
tracked separately (§ Dependencies).

## Scope

In scope: session selection, attention and its events, the relay/feed/merge
architecture, the visibility seam, the `ah agent monitor` surface and line
format, completing a session, acting on events.

Out of scope:

- **Sessions not run under Agent Harbor.** Nothing holds their PTY. The route in
  is importing them into Agent Harbor's history (`ah session import`, see
  [CLI/session.md](CLI/session.md)), which makes them searchable and resumable
  through the existing machinery; they are not live-monitored.
- **Agent-contributed properties** such as owner names and labels (see
  FMON-AREQ10). Projects that want extra properties can add them later through
  the Practices extensibility model ([Enabled-Practices.md](Enabled-Practices.md)):
  a practice would declare the properties and the linters Agent Harbor runs during
  development would enforce their schema. That is a separate spec.
- **Forge-derived visibility.** Deriving access from VCS forge permissions needs
  adapters that belong to the commercial platform. This spec defines the seam and
  the administrator-written rule set (§ Session visibility); a forge could be one
  future source of the same rule set, which is platform territory.
- Changing the inbox, and any operator's own tooling or machines (FM-AREQ15).

## Authoritative Requirements

All `[status:proposed]`. FMON-AREQ1, 2, 3, 5, 6 and 9 restate the operator's
request of 2026-11-03 ("the right architecture, and the right CLI flags for
`ah agent monitor`, so it's very easy for every agent to set up monitoring and the
system to just work") and the needs list given with it. FMON-AREQ8 and 10 to 16
are the operator's statements of 2026-11-04. FMON-AREQ4 and 7 are **author
proposals** the operator has not stated; they are here so the operator can confirm
or strike them.

### FMON-AREQ1: Monitoring just works

A session that has launched other sessions learns when any of them needs
something, with no configuration beyond a documented one-line command, the same
for every supported agent harness that can run a command. Where the active proxy
injects the call, it may pass explicit and non-standard parameters; the default
form serves agents that learned the command from the skill files.

### FMON-AREQ2: Many sessions at once

A reader can follow everything it launched, or select by executor or status,
across the fleet through the hub or on the local executor only.

### FMON-AREQ3: Every need that stops a session is an event

A session waiting for input (question, approval, menu), stopped on a
provider/proxy/account error (including a usage-limit menu), ended its turn and
waiting, exited or crashed, stalled, with dead sub-agents or background runs, and
an executor-level problem each reach the reader with a reason it can act on.

### FMON-AREQ4: At-least-once, deduplicated, never silent (author proposal)

Across reader, daemon, hub and network failures a reader loses no event, a repeat
is recognizable as a repeat, and when completeness cannot be guaranteed the stream
says so in-band. An unreachable source never looks like a quiet fleet.

### FMON-AREQ5: What needs a reply is a state, not a history

A reader that attaches, joins a session to its selection, or lost its place can
learn what needs something now without replaying history.

### FMON-AREQ6: An event leads to the session

From an event, on any executor, the reader can show, read the logs of, prompt and
attach to the session by an id that means the same session everywhere. Answering a
modal menu is as robust as the software can make it (time-of-check/time-of-use
included): the software provides the safety machinery, so an agent need not supply
precise responses to avoid technical errors (operator, 2026-11-04).

### FMON-AREQ7: No reading of terminals by the reader (author proposal)

Detecting a session's state does not require the reader to poll a multiplexer pane.

### FMON-AREQ8: Cheap to read (operator, 2026-11-04)

Anything that lowers the number of tokens an agent consumes is an improvement. The
default output is the most token-efficient format, which is plain text. A line is
one self-contained event in a stable format. A reader is woken only by events that
change what it should do next; a burst of the same issue across sessions is
presented as one line.

### FMON-AREQ9: One CLI vocabulary

Selection, ids, `--server`, `--since` and `--json` mean the same in
`ah agent monitor`, `ah session` and `ah inbox`; no flag lacks a stated purpose.
The words _executor_ and _server_ are used consistently in the spec and in every
UX surface; _host_ is not a term of this spec (operator, 2026-11-04).

### FMON-AREQ10: Mechanically tracked properties only (operator, 2026-11-04)

Selection and ownership use properties the substrate tracks itself, such as who
launched a session and where it runs. Agent-contributed properties are not free
(they cost context) and are error-prone, so no agent is asked to name, tag or
label anything for monitoring to work.

### FMON-AREQ11: Everything goes to the hub; the topology is a star (operator, 2026-11-04)

Every event and attention state is relayed to the hub. Federated hubs are
star-shaped: connections are established toward the central hub to establish
presence, and information flows in both directions over them.

### FMON-AREQ12: Visibility follows access to the session's resources (operator, 2026-11-04)

A reader sees a session only when it can access **all** of the session's resources
(its repositories and the other sensitive resources defined in
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md)). In the open-source hub the
access rules are written by the hub's administrator as configuration; deriving them
from a VCS forge is commercial-platform work and not part of this open spec. The
spec defines the decision seam and the rule set (§ Session visibility).

### FMON-AREQ13: One combined stream, or focused streams (operator, 2026-11-04)

The same command can deliver event streams focused on different things, and a
combined stream so an integration launches a single `ah agent monitor` instead of
several.

### FMON-AREQ14: A session can be marked complete (operator, 2026-11-04)

There is a way to mark a session complete, so its resources can be cleaned up.
(The precise semantics are an author proposal, D3.)

### FMON-AREQ15: No separate retention (operator, 2026-11-04)

The monitor's results are not retained as a store of their own. The stream derives
from data Agent Harbor already retains (per-session queues, AHR files, manager
journals).

### FMON-AREQ16: Sessions without resources are visible unless incognito (operator, 2026-11-04)

A session that accesses no resources is visible to every reader the hub's rules
admit to the workspace, unless it is marked **incognito**. An incognito session is
visible only to its launcher and to those who may drive it.

## Design

### Vocabulary

| Term          | Meaning                                                                                                                                                                                        |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **launcher**  | The session that started another (`launched_by`), recorded mechanically. "Mine" is: sessions I launched, transitively.                                                                         |
| **executor**  | The machine-side daemon and runtime a session runs on, as in [Executor-Enrollment.md](Executor-Enrollment.md). Sessions record the executor they run on.                                       |
| **selector**  | The shared flag set that picks sessions (§ The selector flags).                                                                                                                                |
| **attention** | The per-session state the substrate derives (§ Attention).                                                                                                                                     |
| **focus**     | A group of event kinds a stream can be narrowed to (§ Focus).                                                                                                                                  |
| **feed**      | A server's ordered log of admitted events, with a `feed_id` and a `seq`; the local daemon serves one for its own sessions. An index over retained events, not a separate store (§ Resumption). |
| **reader**    | A named consumer with a stored position (default name: the session id, else `default`).                                                                                                        |
| **epoch**     | A session's registration generation at its origin; a session re-registered on another executor or restarted from scratch starts a new epoch, so its ids restart safely.                        |

### Membership

Session S is _mine_ when I launched S, directly or through sessions I launched.
This is the existing structural `launched_by` relation the inbox already filters
on (`--launched-by`); no new field is added to a session for it. A manager that
re-points its alias to a replacement session (rolling restart,
[Manager-Agent.md](Manager-Agent.md) FM-AREQ24) keeps the sessions the previous
session launched: the selector resolves the alias to its current session and the
launcher chain is followed from the sessions' recorded ancestry, which survives
the swap.

Membership has one definition, used by the selector, the default scope and the
snapshot. Each reader has its own position, so a session visible to two readers
(a manager and its parent) is delivered to each.

Serves: FMON-AREQ1, FMON-AREQ2, FMON-AREQ10.

### The selector flags

One table, identical on `ah session list`, `ah inbox list|watch` and
`ah agent monitor`:

| Flag                        | Selects                                                                                                                           | Purpose                                              |
| --------------------------- | --------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| `--launched-by <ALIAS\|ID>` | sessions that session launched, directly or transitively (existing flag)                                                          | everything a manager launched                        |
| `--executor <NAME\|ID>`     | sessions running on the executor (globs on names; repeatable, OR). Same flag and meaning as `ah session attach --executor`        | an executor problem, an executor going down          |
| `--status <STATUS>`         | lifecycle status as `ah session list --status`, **at the time of the event**, so `ended` events of formerly running sessions pass | drop ended sessions from a list; follow running ones |

`ah agent monitor` also takes `--session <ID>` (below). Different flags combine
with AND. Membership is live. `ah session list` alone also has `--actionable`
(only sessions whose attention is actionable); `monitor`'s default already is.

**Selection changes.** When a session _enters_ a reader's selection (launched, or
the reader's visibility of it begins, § Session visibility) and its attention is
actionable, the stream emits an `attention.snapshot` line for it, so an edge fired
before it joined is not lost.

Serves: FMON-AREQ2, FMON-AREQ5, FMON-AREQ9.

### Attention

```json
{ "state": "input", "reason": "menu", "since": "2026-11-04T11:03:22Z", "actionable": true }
```

| `state`    | Means                                           | `reason`                                                                                                       | Detected by (§ Detectors)    |
| ---------- | ----------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| `ended`    | Terminal, not yet completed                     | `completed`, `failed`, `crashed`, `killed`, `lost`                                                             | lifecycle, reconciliation    |
| `executor` | Its executor has a problem that will stop it    | `disk_low`, `daemon_restarted`, `terminal_gone`, `other`                                                       | daemon self-checks           |
| `unknown`  | Its source is unreachable                       | `source_unreachable`                                                                                           | hub                          |
| `input`    | Waiting for a reply it cannot get itself        | `question`, `approval`, `menu`, `trust`, `login_prompt`                                                        | inbox item, hook, recognizer |
| `provider` | Halted on a provider, proxy or account error    | `proxy_tunnel`, `usage_limit`, `logged_out`, `auth`, `overloaded`, `network`, `other`; `resumes_at` when known | proxy, recognizer            |
| `stalled`  | Not progressing                                 | `command`, `thinking`, `loop`                                                                                  | Anti-Halting detectors       |
| `degraded` | Working, but sub-agents or background runs died | `children_lost`, `background_lost`; `count`                                                                    | session tree                 |
| `idle`     | Turn ended; an inbox item is open for it        | `done_reported`, `no_report`; `inbox` (below)                                                                  | the inbox item               |
| `ok`       | Working                                         | —                                                                                                              | —                            |

Rows are in **precedence order**: the first that holds is the primary state, and
the other conditions that hold are listed in `also`. `reason` `other` carries no
free text. Overlaps are fixed, not left to the order: a prompt screen the
classifier recognises as a provider matter (a usage-limit menu, a login screen) is
`provider` with `menu: true`, not `input`; `executor` and `unknown` never hide a
live prompt, they appear in `also` while a prompt is open. `unknown` replaces a
previously known state once the session's source has been silent for
`source_timeout`, so a session that was `input` when its executor died stops
showing `input`. Whenever the state is `input`, or `provider` with `menu: true`,
attention carries a `prompt_id`: an opaque identity of the prompt, stable while the
same prompt is on screen (cursor movement inside a menu does not change it) and
different for every new prompt, even when state and reason are equal.

**An ended turn is an inbox item.** The session's turn ending with nothing pending
enters the [inbox](Inbox-Prioritization.md) like any other waiting item, and from
there follows
[the answering timeline](Agent-Question-Automation.md#the-answering-timeline):
after `time-to-prepare-draft` (default 1 minute) the manager drafts an answer, and
after `time-to-answer` (default 10 minutes) it answers on the operator's behalf, as
`auto-draft` and `auto-answer` allow. This spec adds no idle timer of its own. The
`idle` attention carries `inbox: { item, state: waiting|drafted, answer_at }`, the
item's current stage. When the operator, a sent draft or an automatic answer ends
the item, attention returns to `ok` and an informational line records how
(`by=operator|draft|auto`). A reader that is itself the manager and wants the
automatic path to run does nothing; one that wants to act first uses
`ah session prompt`.

`actionable` is true for every state but `ok`. A state stops being actionable
when its condition clears. The one state that persists after it has been handled
is `ended`, which stays until `ah session complete` (§ Completing a session).
`attention` appears as `activity.attention` in the session wire object on every
server, so `ah session list|show --json` agree with the stream; `awaiting_input`
stays and equals `state == input`.

Serves: FMON-AREQ3, FMON-AREQ5.

### Detectors

Admission is by detector (§ "Keeping the bar high" of the channel spec). Honest
status of each:

| Kind                                                                                                        | Attention         | Detected by                                                                                                                                                                                                                               | Status     |
| ----------------------------------------------------------------------------------------------------------- | ----------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| `session.awaiting_input`                                                                                    | `input`           | an inbox item entering; hook-sourced when the agent has a hook, else a screen recognizer, labelled heuristic in `awaiting_input_source`                                                                                                   | ☐          |
| `session.provider_blocked`                                                                                  | `provider`        | the Active Proxy classifying upstream responses (401/403, 429 with a limit body and its reset time, 5xx/overload) and the recognizer registry for what the proxy cannot see (proxy tunnel failure banner, usage-limit menu, login screen) | ☐          |
| `session.idle`                                                                                              | `idle`            | the inbox item for an ended turn entering ([Inbox-Prioritization.md](Inbox-Prioritization.md): "ended turn awaiting the user"); `done_reported` when the report states `outcome: done`. No timer of its own                               | ☐          |
| `session.finished`                                                                                          | `ended`           | terminal state; gains `outcome`, `abnormal`                                                                                                                                                                                               | ✓ (extend) |
| `session.lost`                                                                                              | `ended/lost`      | reconciliation ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §4) finding the agent process gone with no recorded exit                                                                                                     | ☐          |
| `session.children_lost`                                                                                     | `degraded`        | a child session or background run reaching failed/vanished while its parent runs (`ah session tree --observed`, `ah agent list-background`)                                                                                               | ☐          |
| `stall.concluded`, `thinking.stall`, `loop.detected`                                                        | `stalled`         | existing detectors                                                                                                                                                                                                                        | ✓          |
| `safety.prompt.parked`                                                                                      | `input/approval`  | existing recognizer                                                                                                                                                                                                                       | ✓          |
| `process.timeout`                                                                                           | `stalled/command` | existing                                                                                                                                                                                                                                  | ✓          |
| `session.slow`, `issue.confirmed`, `manager.corrected`, `workflow.milestone_landed`, other registered kinds | none              | existing; delivered unchanged on the own queue, and on the fleet stream only with the `info` focus                                                                                                                                        | ✓          |
| `session.completed`                                                                                         | none              | `ah session complete`                                                                                                                                                                                                                     | ☐          |
| `session.hidden`                                                                                            | none              | the visibility decision (§ Session visibility)                                                                                                                                                                                            | ☐          |
| `executor.problem`                                                                                          | `executor`        | daemon self-checks: free space of volumes sessions use below `disk_low`; a daemon restart that orphaned sessions; the process that hosts a session's terminal gone (not a multiplexer probe: the daemon supervises that process)          | ☐          |
| `executor.unreachable`, `executor.recovered`                                                                | `unknown`         | the **hub**, when an executor's daemon channel is silent for `source_timeout` without a clean deregistration (a dead daemon cannot report its own death)                                                                                  | ☐          |

Recognizers are fixture-tested per agent and version; they key on structure, not
on text that may be a suggested prompt, and a recognizer that cannot decide yields
no event rather than a wrong one. Kinds above marked ☐ are requested for classes 1
and 2 and registered only with their detector.

Control lines are not session events, ignore the selector and are always delivered:
`feed.snapshot` begin/end, `attention.snapshot`, `feed.gap` (events may have been
lost; a snapshot follows), `source.degraded {server, since}` and its retraction.

### Events

The channel spec's event ([§ Event shape](Agent-Notification-Channel.md#event-shape))
plus the fields a many-session reader needs. Additive: a single-session reader
ignores them; hook and drain-endpoint shapes are unchanged.

```json
{
  "cursor": "c1:…",
  "id": 41,
  "epoch": 1,
  "late": false,
  "ts": "2026-11-04T11:03:22Z",
  "kind": "session.awaiting_input",
  "severity": "warning",
  "source": "executor:exec-a",
  "session": {
    "id": "ses_01JD8Z…",
    "alias": "@worker-1",
    "executor": "exec-a",
    "server": "hub",
    "launched_by": "ses_01JD8A…"
  },
  "attention": {
    "state": "input",
    "reason": "menu",
    "prompt_id": "p7",
    "since": "…",
    "actionable": true
  },
  "summary": "worker-1 is waiting on a menu with 3 options",
  "follow_up": "ah session show ses_01JD8Z…",
  "trust": "substrate"
}
```

- **Subject and queue.** `session` is the **subject** (the session the event is
  about). `queue` is the id sequence the event was written to: a subject's own
  queue, its parent's queue (today's `session.finished`, `session.awaiting_input`,
  which the channel spec publishes to the launcher), or the subject's
  **attention journal**, a separate per-session id sequence for the kinds this spec
  adds. `id` is the position in `queue`.
- **Where new kinds go.** The new kinds (`session.idle`, `session.provider_blocked`,
  `session.children_lost`, `session.lost`, `session.completed`, `session.hidden`,
  `executor.*`) are written to the attention journal and the feed **only**: never
  to the subject's own queue, hook or proxy note, so a worker is not woken by its
  own state. Existing kinds keep their recipients and are additionally relayed to
  the feed.
- **Identity.** An event's key is `queue` + `epoch` + `id`. `cursor` is opaque.
  The own-queue part and the fleet part of one reader report the keys they deliver
  to the same dedup state, so a same-executor child's `session.finished` reaches a
  manager once, not once per part.
- **Epoch.** Assigned by the server the session registers with (the local daemon for
  the local feed) at each registration. When a session re-registers (moves executor,
  restarts from scratch) the previous registrant's unsent outbox is still
  accepted for `source_timeout` x 10, so nothing is lost across the move.
- **Dedup.** Per (queue, epoch) the reader's daemon keeps a delivered prefix and the
  delivered ids above it, and drops an event whose key it holds. A late event with a
  lower id than one already delivered is **delivered**. Ids this reader will never
  see (not selected, informational, folded, dropped on overflow) would stall the
  prefix, so the origin and hub emit a `settled_through` watermark per (queue,
  epoch) that advances it; the set is bounded to 10 000 keys, past which the reader
  gets `feed.gap` and a snapshot rather than unbounded state.
- **Executor events.** `executor.*` events are about no session. Their schema is
  `{kind, executor, affects: {count, ids}, exec_seq}`; the key is `executor` + hub
  epoch + `exec_seq`, a sequence the hub (or, for `executor.problem`, the executor's
  daemon) assigns.
- **Ordering.** Within a queue, `id`. Across queues and sources there is **no**
  order: lines appear in the order the reader's daemon received them. `ts` is the
  origin's clock, and a drained outbox event is `late: true`. Nothing infers
  causality from `ts`.
- **Cursor.** A line's `cursor` encodes the positions of **every** source at that
  line (a vector of source to `seq`), so resuming from any line is sound.
- Retraction and supersession are the channel spec's; the line format marks them.

### Focus

One command, one combined stream by default; `--focus` narrows it, so an
integration that wants only some things still runs a single command and several
differently-focused monitors can run when a harness prefers them.

| Focus       | Delivers                                                                                                                 |
| ----------- | ------------------------------------------------------------------------------------------------------------------------ |
| `attention` | events that enter or change an actionable state, their retractions                                                       |
| `executor`  | `executor.*` events                                                                                                      |
| `journal`   | Manager Journal entries and context deltas ([Manager-Agent.md](Manager-Agent.md) FM-AREQ23; `--scope` narrows within it) |
| `info`      | the non-actionable remainder (`session.slow`, `issue.confirmed`, `session.completed`, …)                                 |

The default is `attention,executor,journal`; `--focus` replaces the default list
(`--focus attention,executor,journal,info` is everything). Control lines are
delivered under every focus. The Manager's canonical monitor is therefore a
filter on this command, merged into the same stream, not a second command.
Whether the workspace feed ([Workspace-Feed.md](Workspace-Feed.md)) joins as
another focus is D8.

Serves: FMON-AREQ13.

### Cost control

The aim is the fewest tokens the agent must read (FMON-AREQ8).

By default a fleet-scope stream delivers events that enter or change an actionable
state, their retractions, and control lines; the own-queue part of the default
stream is unfiltered as today.

Folding is **presentation only**: it never changes which keys count as delivered.

1. **Per session.** Events of one session within the fold window (2 s) fold into
   the last one _of the same kind_; a different kind is never folded away.
2. **Across sessions.** When at least `burst_fold` (default 5) events of the **same
   kind and the same cause** arrive within the fold window, they are presented as
   one line listing the session ids:
   `AH fold <ts> <severity> <kind>/<cause> n=<N> sessions=<ids…> [+K] -> <follow_up>`,
   for example
   `AH fold 2026-11-04T11:03:24Z warning provider/usage_limit n=12 sessions=ses_a1,ses_b2,ses_c3,+9 resumes_at=14:30 -> ah session list --actionable --launched-by @main`.
   The cause is the part of the event that makes the fix the same: the `reason`
   and, where it applies, `resumes_at`, the executor, or the `outcome`. The ids are
   listed in full up to the line cap and then counted (`+K`); the `follow_up` lists
   the rest. The folded keys count as delivered and their state stays in the
   snapshot.
3. **Never folded.** Events of different kinds; and every session that needs a
   reply: `input` states, any state carrying a `prompt_id`, and `idle` items keep
   their own line, so a question is never hidden inside a count.
4. **Executors and sources.** A casualty of an open `executor.problem` or
   `executor.unreachable` folds into that executor's line (with `affects`). A
   `source.degraded` subsumes the `unknown` transitions it causes into that one
   line (with a count), and recovery is one line too, so a hub outage never wakes
   the reader once per session.
5. **Late members.** An event of a fold's kind and cause arriving after the fold
   line was written prints as its own line.

Serves: FMON-AREQ8.

### Snapshot

`feed.snapshot` begin, one `attention.snapshot` line per selected actionable
session, `feed.snapshot` end. It is the level the edges lead to and replaces
history on first attach, after a gap, and for a session joining the selection. It
is computed from per-session attention, which the relay carries as a level-triggered
upsert, so it is correct even when the events behind it are gone.
`--snapshot` prints it and exits. In the line format it is collapsed to one
`AH-CTL … snapshot` line giving the count per state and the `follow_up`
`ah session list --actionable <selector>`, so a restart does not wake the reader once
per session; the same folding rule (§ Cost control) applies to sessions that share a
state and cause.

Serves: FMON-AREQ5, FMON-AREQ8.

### Architecture and data flow

```text
 executor A                       hub (star centre)            reader's executor
 ┌───────────────────────┐        ┌──────────────────────┐     ┌──────────────────────────┐
 │ session queues (truth)│        │ feed: seq, feed_id   │     │ local daemon             │
 │ detectors ─▶ attention│─relay─▶│ attention per session│─SSE▶│  merge(local feed,       │─▶ ah agent
 │ outbox (durable)      │◀─acks──│ visibility decision  │     │   hub feed minus own)    │   monitor
 └───────────────────────┘        │ executor.unreachable │     │  + reader positions      │
 executor B … same                └──────────────────────┘     └──────────────────────────┘
        every arrow is carried on a connection the daemon opened outbound to the hub
```

1. **Origin.** Per-session queues and ids on the session's executor stay the source
   of truth. Attention is updated in the same transaction that publishes the event.
2. **Relay.** A daemon copies **every** admitted event and attention upsert of the
   sessions it registered with a hub into a durable **outbox** and sends them over
   its existing outbound hub connection ([Auto-Daemonization.md](Auto-Daemonization.md)
   § AHR streaming upstream), deleting a row on the hub's acknowledgement. Nothing
   is withheld from the hub. An outage only grows the outbox; on overflow it drops
   the oldest non-actionable rows and relays a `feed.gap` for the session. On a
   clean shutdown the daemon deregisters. The topology is the federated-hub star:
   executors and readers never connect to one another, only to the hub, and
   information flows both ways on those connections (events up, feed and commands
   down).
3. **Hub feed.** The hub appends each event (assigning `seq`) and keeps the latest
   attention per session. It **accepts events and attention for a session only from
   the daemon that registered it** and rejects a mismatch, so one daemon cannot
   preempt by dedup or forge another's session. It serves `GET /api/v1/feed/events`
   (SSE, `Last-Event-ID`/`since`, selector and focus as query parameters) and `GET
/api/v1/feed/attention`. Every delivery passes the session visibility decision
   (below), never trusting the event. `ah session list` reads the same attention.
   The hub owns `executor.unreachable`.
4. **Merge.** The reader's local daemon serves the same endpoints for its own
   sessions and, in Connected Servers Mode, subscribes to each server's feed with
   the hub's events for its own origin excluded, so each session has exactly one
   source. It stores one position per source and the dedup state under the reader's
   name, and advances them after the line is written (at-least-once on a crash
   between write and store; the key makes the repeat recognizable).
5. **Reader.** `ah agent monitor` talks to its local daemon, auto-spawned as for
   every `ah session` command. **Sandboxed readers:** a sandbox hides the daemon
   database and serves a monitor only its own session (channel spec § The command).
   A fleet scope therefore needs a daemon route authorized by the session's
   capability token ([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) § Daemon
   authentication) and limited to sessions the caller launched; this spec requires
   it (§ Dependencies). Where it is absent the command fails **in-band** naming what
   is missing and keeps streaming the own queue; it never silently narrows.

**Resumption.** With a stored position the command continues. A first attach
receives the snapshot, then live events. `--since start` replays what the retained
stores below still hold; `--since now` skips the snapshot; `--since <cursor>`
resumes from a cursor a line carried. A cursor from another feed, or pointing
before what those stores retain, yields `feed.gap` and a snapshot, never a silent
skip. `--until-event` commits its position at the **next** invocation's start, not
on printing, so an agent that died before reading the output sees the event again.

**No retention of its own.** The monitor keeps no store of results. The stream is
derived from data Agent Harbor retains anyway: the per-session queues (at the
origin, and as the session's history on the hub), the AHR session recordings and the
Manager journals. The hub's `seq` indexes events in that history; it has no expiry
setting of its own, and an event lives as long as its session's retained history
does. The only state specific to monitoring is the reader positions and the dedup
state, which are bounded (§ Events, Dedup). Nothing in this spec promises replay
beyond what those stores keep; when they have less, the reader gets a gap notice
and a snapshot.

**Failure behaviour.**

| Failure                                  | Reader sees                                                                                                                                                    |
| ---------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Hub unreachable from the reader's daemon | `source.degraded` once; local sessions keep flowing; hub-sourced sessions become `unknown` after `source_timeout`; on return, replay from position, retraction |
| Hub unreachable from executor A          | after `source_timeout` the hub raises `executor.unreachable` for A's sessions; on reconnect the outbox drains (`late`) and `executor.recovered` follows        |
| Executor A down, daemon killed           | `executor.unreachable`; sessions `unknown`                                                                                                                     |
| Executor A shut down cleanly             | deregistration: its sessions are `ended` or `unknown/deregistered` without an alarm                                                                            |
| Hub database replaced                    | new `feed_id`: `feed.gap`, snapshot                                                                                                                            |
| Local daemon down and cannot start       | exit 75 with a stderr message; a harness that supervises the process sees the exit                                                                             |
| Reader killed and restarted              | resumes from its position; repeats only inside the write-to-store window, and they are recognizable                                                            |
| Session not registered with any hub      | visible only on its own executor's local feed (§ Dependencies)                                                                                                 |

No step reads a multiplexer. Recognizers read the recorded PTY stream and proxy
traffic the daemon already holds.

Serves: FMON-AREQ4, FMON-AREQ7, FMON-AREQ11, FMON-AREQ15.

### Session visibility

Whether a reader may see a session is **one decision point**, the _session
visibility decision_, evaluated at the hub:

```text
visible(reader identity, session) -> visible | hidden
```

- The **session resource set** is `HistoryExposedRepos(S)` (the repositories whose
  code or files the session has been exposed to,
  [Credentials-Management.md](Credentials-Management.md)) together with the
  sensitive resources in the session's `data-sources` grant
  ([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md)).
- **Rule 1 (operator).** A reader sees a session only when the rules grant it access
  to **all** of the session's resources.
- **Rule 2 (operator).** A session whose resource set is empty is visible to every
  reader that can reach the workspace under the existing org and team membership
  ([Organizations-and-Teams.md](Organizations-and-Teams.md)), unless it is
  **incognito**; an incognito session is visible only to its launcher and to those
  who may drive it. A session that later becomes resource-bearing is governed by
  Rule 1 from then on.
- **Where it runs:** at the hub, **per event** and per snapshot delivered to a reader,
  so a reader never receives what it could not have read at the source. The
  selector, the snapshot, `attention` in `ah session list`, `follow_up` and the feed
  endpoints all call the one decision. The alternative, evaluation at the origin,
  is stricter but harder to keep consistent (D1).

**The rule set.** The hub reads an administrator-written rule set that grants a
reader (a person or a role) access to named resources. It reuses the existing
organization configuration rather than a parallel model: readers are the `id`s of
`[[org.people]]` and `[[org.roles]]` in
[Configuration.md](Configuration.md#organization-people-and-grants-as-configuration)
(a person is matched by `ah-user-ids`, the authenticated user the hub already
knows), and the rules are ordinary configuration, so layering and pins apply: in a
self-managed hub the in-tree `[org]` sections are the source, and an org that wants
rules developers cannot alter pins them. Minimal shape (format and location are
D2):

```toml
[[org.access]]
readers   = ["role:developers", "person:zahary"]   # ids from [[org.roles]] / [[org.people]]
resources = ["repo:agent-harbor/agent-harbor", "repo:agent-harbor/third-party-*",
             "data-source:team-mail"]              # repositories as in [repositories]; data sources by name; globs
```

- A reader is granted a resource if **any** `[[org.access]]` entry names one of the
  reader's ids (the person, or a role the person holds) and a resource pattern that
  matches. The result is the union; there are no deny entries.
- **A missing rule means deny.** A resource no entry grants to the reader hides
  every session that touches it.
- The `grants` vocabulary of `[[org.roles]]` (the fixed `RequestCategory` set) is
  unchanged: it grants authority to act, these rules grant the right to see.
- The hub re-reads the rules when its configuration changes; the next event or
  snapshot uses them, and a reader that loses access to a resource of a running
  session gets the `session.hidden` line below.

**Forge-derived rules** (deriving the same rule set from what a VCS forge grants each
person on each repository) are supplied by the platform repository, if at all, as a
source of the same rule set or as another implementation of the decision point. They
are not specified here.

**Edge cases** (author proposals, D1):

- A session **turning incognito mid-run** is hidden from everyone but its launcher
  and those who may drive it, by the same `session.hidden` line.
- A session **becoming resource-bearing** (it reads a restricted source, so its set
  grows) is governed by Rule 1: a reader whose rules do not grant every resource
  now loses it.
- When a reader that could see a session no longer can, it gets one `session.hidden`
  line carrying only the session id, the session leaves its snapshots, and later
  events are not sent. When the reader can see it again, the session re-enters
  through an `attention.snapshot` line.

**The incognito flag** (a proposal, and a pending amendment to
[CLI/session.md](CLI/session.md) launch flags and the REST launch fields). The only
existing use of the word is `ah ask --incognito`, an ephemeral provider conversation
([Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md)), a
different notion; no session visibility flag exists. This draft proposes exactly
one: `--incognito` on `ah session new` and the launchers sharing its options,
recorded on the session. Whether to reuse that name given the clash is D1.

Serves: FMON-AREQ12, FMON-AREQ16.

### The command

```text
ah agent monitor [SELECTOR] [--session <ID>...] [--local | --server <NAME|URL>]
                 [--focus <FOCUS>...] [--name <READER>]
                 [--since <CURSOR|start|now>] [--snapshot | --until-event]
                 [--format line|json] [--database <PATH>]
```

| Flag                           | Purpose                                                                                                                                                                        |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| selector flags                 | § The selector flags                                                                                                                                                           |
| `--session <ID>` (repeatable)  | Exactly these sessions (id, prefix, `@alias`). One id and nothing else is today's command: its `--since <event-id>` and exit-at-end                                            |
| `--local`                      | This executor's sessions only, never contacting a server                                                                                                                       |
| `--server <NAME\|URL>`         | One server's feed, resolved as for `ah session --server`; default: the federated view                                                                                          |
| `--focus <FOCUS>`              | Narrow the combined stream to these groups (§ Focus); comma-separated or repeated                                                                                              |
| `--name <READER>`              | Name the stored position; two readers of one scope (a stream and a scheduled wake) need two names                                                                              |
| `--since <CURSOR\|start\|now>` | Override the stored position. A bare integer is an **own-queue event id** (so existing re-arm instructions keep working) and is refused with a selector or several `--session` |
| `--snapshot`                   | Print the actionable set, exit 0: for agents that wake on a timer                                                                                                              |
| `--until-event`                | Print the next event or batch, exit 0: the blocking form for a background command whose exit wakes its caller                                                                  |
| `--format line\|json`          | `line` (default; § Line format) or `json`, one object per line                                                                                                                 |
| `--database <PATH>`            | As today; single `--session` on this executor only, refused with a fleet scope                                                                                                 |

(`--scope` of [Manager-Agent.md](Manager-Agent.md) FM-AREQ23 filters Manager Journal
entries inside the `journal` focus; the selector uses other names so the two never
collide.)

**Default scope.** With no selector and no `--session`, **or** with a lone
`--session` naming the caller's own session (`AH_SESSION_ID`; `--database` then
only locates the own queue): inside a session, the **own** queue (today's
behaviour, including the `monitor` presence heartbeat and proxy-note
de-duplication, still keyed `monitor` for that part, and `--since <int>` applying
to it) **merged with** `--launched-by <my alias, else id>`. Outside a session the
command **refuses** with a message that names the choices (`--launched-by <ALIAS|ID>`
or `--session <ID>`) unless one of them is given. The lone own-`--session` form is
what the proxy bootstrap and re-arm commands already run
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § The bound
command), so they need no change, and the monitor they start becomes a manager's
fleet monitor the moment it launches a session. The process evaluates membership
continuously, also while it has launched nothing. `--name` and the stored position
apply to the fleet part only. A session that launched nothing sees today's own
stream (in the new default framing, below). The default scope ends when the own
session ends, as today.

The active proxy that injects the bootstrap controls the parameters it passes, so
the full automation may use explicit or non-standard parameters; the default
exists for agents that were told to drive Agent Harbor after reading its skill
files.

**Sandbox.** Where the capability-token route is absent, the _default_ scope is
exactly today's own-queue stream, silently (one `debug` log line), because no
fleet scope was asked for; an _explicit_ selector fails in-band, naming the missing
route. Until the route ships, a sandboxed manager therefore gets no fleet part
(§ Dependencies).

Exit: `0` after `--snapshot`/`--until-event` or when a single `--session` ends; `2`
usage; `75` the stream cannot be maintained (restart it), also when a newer attach
with the same reader name supersedes this one. An explicit-selector stream
otherwise never ends. `--until-event` with nothing actionable blocks until there is
an event; it never exits immediately. `--snapshot` with nothing actionable prints
nothing and exits 0.

**Reader names** are scoped to the authenticated principal, so no session can read
or advance another's position. One reader name has one attached monitor: a newer
attach takes over and the older exits 75, so a re-arm racing a stale process cannot
corrupt the position.

**The default format changes.** Today the command defines only `json`, as its
default. The default becomes `line` for every scope, because the plain-text line is
the most token-efficient form (FMON-AREQ8); `--format json` is the explicit,
unchanged machine form. What the repository showed when this was written:

- The proxy's bootstrap runs `AH_SESSION_ID=<id> <ah> agent monitor --session=<id>
--database=<path>` with no `--format`
  ([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § The bound
  command). Its output is read by the agent as a tool result, not parsed, so it
  simply becomes cheaper. The command string does not change.
- The only parsers of the default output in the repository are tests, which decode
  one JSON object per line: `crates/ah-cli/tests/monitor_bootstrap_harness.rs`
  (the `one event per line` check) and the `ah agent monitor` tests in
  `crates/ah-cli/tests/agent_monitor.rs`. They pass `--format json` after this
  change (§ Tests to add, item 15).
- **This is a breaking change for any external script** that parses the default
  output; it must add `--format json`. Release notes say so (D6).

Serves: FMON-AREQ1, FMON-AREQ8, FMON-AREQ9, FMON-AREQ13.

### Line format

For harnesses that wake on each stdout line (Claude Code's Monitor tool) and agents
that read text. Stable, prefix-greppable, one event per line:

```text
AH <ts> <severity> <state>/<reason> <session-id> <alias|-> <executor>: <summary> -> <follow_up>
AH <ts> <severity> <kind> <session-id> <alias|-> <executor>: <summary> -> <follow_up>
AH fold <ts> <severity> <kind>/<cause> n=<N> sessions=<ids…> [+K] -> <follow_up>
AH-CTL <ts> <kind> <detail>
```

The first form is for an event with an attention state; the second for one
without (own-queue events such as `session.slow`).

```text
AH 2026-11-04T11:03:22Z warning input/menu ses_01JD8Z4C… @worker-1 exec-a: waiting on a menu with 3 options -> ah session show ses_01JD8Z4C…
AH-CTL 2026-11-04T11:09:00Z source.degraded hub unreachable since 11:08:30Z; local sessions only
```

- The session id and `server` are printed in full (JSON and line agree) and only if
  they match `[A-Za-z0-9._:-]+` (else the line is dropped and counted in a
  `source.degraded` detail), since `follow_up` is built from them and an agent may
  run it.
- A line whose event supersedes an earlier one is prefixed `AH~` for a retraction
  (the earlier need is over) and `AH=` for a replacement (it still holds, restated);
  `late` events carry a trailing `[late]`. `AH-CTL` lines carry a `follow_up` where
  one exists.
- `alias` and `executor` are printed only if they match `[A-Za-z0-9._@-]+` (else
  `?`). A `summary` produced by the substrate is printed as is; a `trust: external`
  summary (text the agent or its screen produced) carries a trailing `[external]`
  marker. Control characters are escaped. A line is data, never an instruction.
  `reason: other` carries no free text.
- At most 400 characters: when over, the **summary** is truncated (marked `…`); the
  ids and `follow_up` never are.

### One-liners

| Harness                                           | Command                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code in Agent Harbor                       | Nothing: the bootstrapped monitor covers the sessions it launched. By hand: Monitor tool, `ah agent monitor`, persistent                                                                                                                                                                                                                     |
| Claude Code outside Agent Harbor                  | Monitor tool, `ah agent monitor --launched-by <ALIAS\|ID>`, persistent                                                                                                                                                                                                                                                                       |
| Hook-delivered agents (Codex, Gemini CLI, Cline…) | Nothing: `ah agent notification-hook` drains the same scope as reader `hook:<session>`, and defers to an attached monitor stream of that session by its presence record (fleet notices are a distinct projection added to the hook with a protocol bump, since the drain notice refuses unknown keys; the hook needs the same sandbox route) |
| Any agent with a background-command facility      | Background command `ah agent monitor --launched-by <ALIAS\|ID> --until-event`; its exit wakes the agent, which re-runs it                                                                                                                                                                                                                    |
| Any agent with a scheduler                        | Each wake: `ah agent monitor --launched-by <ALIAS\|ID> --snapshot`                                                                                                                                                                                                                                                                           |

Serves: FMON-AREQ1.

### Completing a session

```text
ah session complete <SESSION_ID>...
```

The operator needs a way to mark a session complete so its resources can be cleaned
up (FMON-AREQ14). The semantics below are an author proposal (D3):

- It applies to a session whose attention is `ended`. A session that has not ended
  is refused, naming its state (stop it first with `ah agent kill`).
- It needs the drive privilege on the session (D2).
- It records who completed it and when, ends the session's attention (the session
  leaves every snapshot), and emits an informational `session.completed`.
- It marks the session's resources (workspace view, branch, recordings' working
  state) as **released by their owner**, so the reaper
  ([Task-Resource-Management.md](Task-Resource-Management.md)) reclaims them
  without waiting for the abandonment threshold. It deletes nothing itself.

Serves: FMON-AREQ14.

### Acting on events

Every line carries the session's full server id and executor; session commands on
that id route through the local daemon to the right executor
([CLI/session.md](CLI/session.md#ah-session-list)).

| Attention                       | `follow_up`                       | Then                                                                                         |
| ------------------------------- | --------------------------------- | -------------------------------------------------------------------------------------------- |
| `input`, `provider` with a menu | `ah session show <id>`            | text: `ah session prompt <id> "<text>"`; menu or approval: `ah session prompt <id> --keys …` |
| `provider`                      | `ah session show <id>`            | prompt to resume after the cause clears                                                      |
| `stalled`                       | `ah agent evidence show <bundle>` | `ah session logs <id> --tail`, `ah agent kill`                                               |
| `idle`                          | `ah session report <id>`          | wait for the draft/answer timeline, or `ah session prompt` first                             |
| `ended`                         | `ah session report <id>`          | new work via `ah session prompt`, or `ah session complete <id>`                              |
| `degraded`                      | `ah session tree <id> --observed` |                                                                                              |
| `executor`, `unknown`           | `ah executor show <executor>`     |                                                                                              |

`ah session attach <id>` works for a person at any time.

**Answering a modal menu.** A text prompt cannot dismiss a modal menu, so:

```text
ah session prompt <SESSION_ID> --keys <KEY>... [--prompt <PROMPT_ID>]
```

`--keys` takes `Enter Up Down Left Right Escape Tab Space` or a single printable
character. The safety is the daemon's, not the agent's. The daemon on the session's
executor, which owns the PTY and the recognizer:

1. **Compares to what the caller was shown.** For each (caller, session) it records
   the `prompt_id` it last delivered to that caller (in a stream line, a snapshot,
   or `ah session show`). Keys are applied only if the prompt on screen now is that
   one. The agent does not pass a token for this; `--prompt` exists only to name a
   prompt explicitly (scripted use).
2. **Decides under a lock.** It takes the session's terminal-input lock, first
   processes the PTY output it has already received, then reads the current prompt
   from its own screen model (never from the hub's relayed copy), and checks that a
   modal prompt (state `input`, or `provider` with `menu: true`) exists and matches.
3. **Checks before every key.** The check and the write of each key happen under
   that lock, and the next key is sent only after the screen settles and the same
   `prompt_id` is still on screen (cursor movement inside the menu keeps it).
4. **Fails closed.** On any mismatch (`stale_prompt`: a different prompt; `no_prompt`:
   none) it sends nothing further, and answers with the keys already sent (if any)
   and the **current** prompt in the monitor's line format, marking it as shown to
   the caller. The agent reads it and adapts; the command exits non-zero (status 3,
   D7). There is no retry and no `--force`.
5. **Records.** Driver permission is required; the keys, the `prompt_id`, the caller
   and the result are recorded in the session history.

A residual window remains by nature (the agent's UI is a separate process): output
arriving between the final screen read and the write of one key. Per-key
verification and the lock bound it to that single key; the spec does not claim zero.

Serves: FMON-AREQ6.

### Configuration

```toml
[monitor]
source_timeout = "90s"   # silence after which an executor or feed is unknown
burst_fold     = 5       # same-kind-same-cause events folded into one line
fold_window    = "2s"
disk_low       = "5GiB"  # executor.problem threshold per session volume
```

There is no retention setting (FMON-AREQ15). The answering-timeline knobs
(`time-to-prepare-draft`, `time-to-answer`, `auto-draft`, `auto-answer`) belong to
[Agent-Question-Automation.md](Agent-Question-Automation.md) and are not repeated.

### Dependencies and amendments

Depends on, without duplicating: the hub carrying every running session with its
executor and a label
([issue](../issues/2026-10-27-a-session-launched-directly-on-a-fleet-host-never-reaches-the-fleet-hub.org),
[issue](../issues/2026-11-02-a-direct-session-on-the-hub-has-no-label-without-description-and-no-branch-or-commit.org)
and the hub-session-identity work); aliases
([CLI/session.md](CLI/session.md#planned-changes-session-aliases-descriptions-and-questions))
as how a manager is named (until they ship, its id); the capability-token daemon
route of § Architecture, point 5, which does not exist today; and the inbox item for
an ended turn and its answering timeline
([Agent-Question-Automation.md](Agent-Question-Automation.md), proposed).

**Pending amendments** (not yet made, each needed before implementation): REST
`/api/v1/feed/*` in `REST-Service/API.md`; a daemon-channel operation for sending
keys with the checks above; the capability-token route in
`Sensitive-Data-Sources.md`; the full synopsis of `ah agent monitor` in the channel
spec; the hook protocol bump; new kinds in the Triggers table's immediate list; the
the `[[org.access]]` rule set in `Configuration.md` (D2); the `--incognito` launch flag in `CLI/session.md` and the REST launch fields (D1).

Amendments made with this draft, all marked draft: the channel spec (many-session
form; new kinds; delivery to a launcher on another executor is by the feed, since a
queue lives in one executor's database), `CLI/session.md` (selectors, `attention`,
`complete`, `prompt --keys`), `CLI/inbox.md` (selectors), `Manager-Agent.md`
(FM-AREQ16 and the Triggers table).

## Open Decisions

The operator's 2026-11-04 decisions are in § Authoritative Requirements and are no
longer open. What remains are author proposals the operator should confirm or
change; the draft implements the first option of each.

**D1. Visibility edge cases and the incognito flag.** The operator's Rules 1 and 2
are fixed. Proposed: the hub evaluates per event _(recommended; the alternative is
origin evaluation, stricter and harder to keep consistent)_; a set that grows or a
session that turns incognito hides it from affected readers with one
`session.hidden` line; and the flag is spelled `--incognito` on `ah session new`,
although `ah ask --incognito` means an ephemeral provider conversation (a different
name, such as `--private`, avoids the clash).

**D2. Format and location of the access rule set.** The existing organization
configuration has a home for readers (`[[org.people]]`, `[[org.roles]]`, pinnable,
layered) but none for resource access: a role's `projects` scope names workspace
projects and `grants` is the fixed request-category set. Proposed: a new
`[[org.access]]` array in the `org` fragment, readers by person or role id,
resources as `repo:` and `data-source:` patterns, union semantics, missing means
deny _(recommended)_. Alternatives: a `resources` key on `[[org.roles]]` (shorter,
but only role-keyed); or a separate file read only by the hub. Also open: whether a
team workspace needs privileges beyond the drive privilege for `complete` and
`prompt --keys` (this draft uses the drive privilege, per
[Organizations-and-Teams.md](Organizations-and-Teams.md)).

**D3. Semantics of `ah session complete`.** (a) Only for an `ended` session; ends
its attention; releases its resources to the reaper; emits `session.completed`
_(recommended)_. (b) Also usable on a running session, which then stops it. (c)
Complete is a lifecycle feature specified elsewhere and this spec only references
it.

**D4. Outside-session scope.** The command refuses without `--launched-by` or
`--session` (as drafted). Alternative: also accept a lone `--executor` or `--status`
as a fleet-wide scope, relying on the visibility decision to bound it.

**D5. Focus groups.** `attention`, `executor`, `journal`, `info`, with the default
`attention,executor,journal`, and `--focus` replacing the retired `--include-info`.
Names and grouping are proposals.

**D6. Default format flip.** The default is `line` for all scopes and the line gets
a second shape for events without attention and an `[external]` marker for
agent-produced text. Parsers need `--format json`; release notes announce it.
Alternative: keep `json` the default where the output is not a tool result.

**D7. Menu answering details.** The "last shown to this caller" default, the
optional `--prompt`, per-key verification under a lock, exit status 3 on a refusal,
no retry and no `--force`. Alternative: one retry against the new prompt.

**D8. Workspace feed as a focus.** (a) Keep session attention a separate feed with
the workspace feed (commits, plans, issues) unchanged, and add it later as a
`workspace` focus of this command _(recommended)_. (b) Fold session attention into
the workspace feed's one ordered log.

**D9. Fold rules.** `burst_fold` 5, fold window 2 s, the cause definition, and the
never-fold list (`input`, anything with a `prompt_id`, `idle`). The operator's goal
is the fewest tokens; a lower threshold folds more.

**D10. Proposed numbers and vocabularies.** `source_timeout` 90 s, `disk_low`
5 GiB, the 400-character line cap, exit status 75, the 10 000-key dedup bound, the
attention precedence order and the reason vocabularies are the author's proposals.

**D11. Idle presentation.** An ended turn shows as `idle` attention carrying the
inbox item's stage (`waiting|drafted`), with an informational line when it is
answered. Alternative: report it only as the inbox item, with no `idle` state.

## Tests to add

Integration tests with real processes, SQLite and PTYs. The one fake is a scripted
agent TUI printing the screens the recognizers must classify, because real agents
cannot be driven into a usage limit or a proxy failure on demand; the test header
says so.

1. **Membership:** a launcher chain of three sessions; `--launched-by` and the
   default scope select the transitive set; a re-pointed alias keeps its sessions;
   no agent-contributed property is read anywhere (the selectors work with none
   set).
2. **Selector parity:** one fixture fleet; the three selectors choose the same
   sessions in `ah session list` and in `ah agent monitor --snapshot`, and the
   sessions of the items `ah inbox list` returns are a subset of them. `--status` is
   evaluated at event time on a stream and at call time in `list`/`--snapshot`; a
   test pins both, and the `ended` event of a formerly running session passes a
   `--status running` stream.
3. **Selection change:** a session already in `input` that enters a selection
   (launched into it, or made visible) produces an `attention.snapshot` line.
4. **Attention table:** from recorded screen fixtures per agent version (question,
   approval, menu, trust, login, usage-limit menu, proxy-tunnel banner, a dim
   suggested prompt that must _not_ read as input, a running background command
   that must _not_ read as idle, crash) and proxy responses (401, 429 with and
   without reset, 5xx); precedence; `unknown` replacing a stale `input`.
5. **Ended turn:** the turn ending creates the inbox item; `idle` attention shows
   `waiting`, then `drafted` after `time-to-prepare-draft`, then returns to `ok`
   with a `by=auto` line after `time-to-answer` under `auto-answer`; an operator
   answer ends it at any stage; no timer other than the inbox's exists.
6. **Relay under outage (property test):** two daemons and a hub, random kills and
   restores; every emitted key is delivered at least once and every repeat shares
   its key; a late lower id is delivered, not dropped; a daemon posting for a
   session it did not register is rejected; connections are only ever outbound to
   the hub.
7. **Resume (property test):** kill the reader at random points, including between
   write and position store and, for `--until-event`, before the output is read:
   no loss; repeats recognizable.
8. **Gaps:** wiped hub database, a cursor pointing before the retained history, a
   cursor from another feed: each yields `feed.gap` then a snapshot; no replay is
   promised beyond the retained stores.
9. **Snapshot equals level** after random event sequences, against `ah session list
--json`.
10. **Executor faults:** SIGKILL a daemon → `executor.unreachable` within
    `source_timeout`, sessions `unknown`; restart → `executor.recovered`, drained
    outbox; clean shutdown → no alarm; full test volume →
    `executor.problem/disk_low`.
11. **Folding:** twelve sessions reach `provider/usage_limit` with the same reset
    within the window → one `AH fold` line listing the ids; two different reasons →
    two lines; eleven `input` sessions → eleven lines; a late member prints alone;
    folded keys count as delivered and appear in the snapshot.
12. **Zero setup:** a session started with no flags that launches a worker gets the
    worker's `input` line without restarting its monitor; the monitor's `monitor`
    presence and note de-duplication still hold; a session that launched nothing
    gets the same events as today's stream, line-framed; `--since <int>` still works
    in the default scope.
13. **Sandbox:** a sandboxed manager reaches launched sessions only through the
    capability-token route and gets an in-band error, not a silent narrowing, where
    the route is absent.
14. **Line format:** golden lines for all four shapes; an alias with newlines, ANSI
    escapes or an instruction-like sentence prints `?`; an `[external]` summary is
    marked; a 10 KB summary keeps ids and `follow_up`; the snapshot collapses to one
    line.
15. **Default format migration:** with no `--format` the output is line text and
    every in-repo parser (`monitor_bootstrap_harness`, `agent_monitor`) passes
    `--format json` and still decodes one object per line; the bootstrap command
    string is unchanged.
16. **Visibility:** with an `[[org.access]]` fixture a reader sees a session only
    when the rules grant it every resource; one not granted resource hides it; a
    resource no entry names is denied; a role grant and a person grant both work;
    a session with an empty resource set is visible to every reader admitted to the
    workspace and an incognito one only to its launcher and drivers; when a session
    reads a restricted source or turns incognito, the affected reader gets exactly
    one `session.hidden` line and loses it from snapshots; a configuration change
    that removes a grant does the same; the decision is evaluated at the hub per
    event, and a stub policy swapped in through the seam changes the outcome.
17. **Cross-executor action:** event on executor A, `show|logs|prompt|attach` from
    executor B by the id in the line.
18. **Modal menu:** in the scripted TUI, `prompt --keys` dismisses the menu the
    caller was shown; when the screen changed before the call it sends nothing,
    exits 3 and prints the new prompt, after which a second call with the same keys
    succeeds; a change between two keys of a sequence stops the sequence and reports
    the keys already sent; cursor movement inside the menu does not count as a
    change; a caller never shown a prompt is refused and shown it; a hub-relayed
    stale `prompt_id` cannot cause a send (the daemon uses its own screen).
19. **Complete:** `ah session complete` on an `ended` session removes it from the
    snapshot, emits `session.completed`, marks its resources released to the reaper
    and requires the drive privilege; on a running session it is refused.
20. **Refusals:** no selector outside a session lists the options; `--database` with
    a fleet scope; a bare integer `--since` with a selector.

## Implementation gap

Everything above is unimplemented. The first slice making the common case work:
the local feed and merge in the daemon, the default scope, `session.awaiting_input`
and `session.finished` attention, `--format line` as the default. The hub relay and
the visibility decision, provider and idle detectors, executor events, `complete`,
the sandbox route and daemon-verified `--keys` follow.

## Cross-links

- [Agent-Notification-Channel.md](Agent-Notification-Channel.md) — queue, event shape, delivery policy.
- [Notification-Routing.md](Notification-Routing.md) — the router the queue is a sink of.
- [Manager-Agent.md](Manager-Agent.md) — FM-AREQ16, FM-AREQ23, Triggers.
- [Inbox-Prioritization.md](Inbox-Prioritization.md), [CLI/inbox.md](CLI/inbox.md) — the inbox this reuses.
- [Agent-Question-Automation.md](Agent-Question-Automation.md) — the answering timeline for an ended turn.
- [CLI/session.md](CLI/session.md) — session commands and ids.
- [Auto-Daemonization.md](Auto-Daemonization.md) — daemon and hub connection.
- [Executor-Enrollment.md](Executor-Enrollment.md) — executors.
- [Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) — data-source grants, daemon authentication.
- [Credentials-Management.md](Credentials-Management.md) — the exposed-repository set.
- [Organizations-and-Teams.md](Organizations-and-Teams.md) — team workspace privileges.
- [Enabled-Practices.md](Enabled-Practices.md) — where project-specific properties would come from.
- [Task-Resource-Management.md](Task-Resource-Management.md) — the reaper that reclaims completed sessions' resources.
- [Agent-Session-Supervision.md](Agent-Session-Supervision.md) — reconciliation that detects lost sessions.
- [Agent-Anti-Halting.md](Agent-Anti-Halting.md) — stall detectors.
- [Workspace-Feed.md](Workspace-Feed.md) — the other feed (workspace activity); see D8.
