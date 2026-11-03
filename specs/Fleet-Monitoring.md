<!--
SPDX-FileCopyrightText: 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Fleet Monitoring (`ah agent monitor` over many sessions)

> **Status:** Draft, awaiting operator approval (2026-11-03). Nothing here is
> implemented. No person has approved it, so every requirement is
> `[status:proposed]` and every open decision in § Open Decisions is the
> operator's to make. Numeric defaults (timeouts, thresholds, caps) are
> proposals, listed in D12.

## Summary

[Agent-Notification-Channel.md](Agent-Notification-Channel.md) gives one agent
the events of **one** session queue on **one** host. A manager that owns dozens
of sessions on many hosts needs one stream that says _which of my sessions needs
something now, and what_, whatever host it runs on, that survives restarts and
outages, and that starts with one command nobody had to configure.

This spec adds that without a second system:

- **Scope.** `ah agent monitor` selects _many_ sessions with the selector flags
  `ah session list` and `ah inbox` share. Run with no flags inside an Agent
  Harbor session it streams the session's own queue **and** the sessions it owns.
- **Ownership.** A session records an **owner** and **labels** at launch, set by
  flag or environment variable and inherited by sub-sessions.
- **Attention.** Every session has an `attention` state: the substrate's answer to
  "does this need someone, and what kind of reply". Events are the edges; a
  snapshot is the level.
- **Transport.** Each host's daemon keeps per-session queues as the source of
  truth and relays admitted events to the hub's **feed** over the connection it
  already holds. The reader's daemon merges its local sessions with the hub feed
  and stores the reader's position, so a restarted reader resumes by running the
  same command.
- **Acting.** Every line carries a session id that works on any host and a
  `follow_up` command.

It reuses the per-session queue, ids, retraction and supersession of the channel
spec, the inbox's `--launched-by`, and `ah session status|prompt|show|logs|attach`.

## Evidence this addresses

Managers learn what sessions need by reading terminal panes on a timer. A pane
outlives the work it shows, a dim suggested prompt reads as typed input, and a
modal menu cannot be answered through a text channel. The needs managers act on:
a question, approval or menu; a provider or proxy error (proxy tunnel failure,
usage limit, logged-out account); idle after reporting "done"; crashed or exited;
stalled; dead sub-agents or background runs; a host problem (disk full, daemon
down, the process hosting a session's terminal gone). The hub's session list
carries `awaiting_input`, `awaiting_input_source` and `host` but omits sessions
and leaves `task` and workspace empty; that is tracked separately (§ Dependencies).

## Scope

In scope: session selection, ownership and labels, attention and its events, the
relay/feed/merge architecture, the `ah agent monitor` surface and line format,
acting on events.

Out of scope: sessions not run under Agent Harbor (nothing holds their PTY, so
their state could only be had by polling a multiplexer; the route in is launching
them under Agent Harbor, D10); changing the inbox; any operator's own tooling or
machines (FM-AREQ15).

## Authoritative Requirements

All `[status:proposed]`. FMON-AREQ1, 2, 3, 5, 6 and 9 restate the operator's
request of 2026-11-03 ("the right architecture, and the right CLI flags for
`ah agent monitor`, so it's very easy for every agent to set up monitoring and the
system to just work") and the needs list given with it. FMON-AREQ4, 7, 8 and 10 are
**author proposals** the operator has not stated; they are in this section so the
operator can confirm or strike them.

### FMON-AREQ1: Monitoring just works

A session that owns other sessions learns when any of them needs something, with no
configuration beyond a documented one-line command, the same for every supported
agent harness that can run a command.

### FMON-AREQ2: Many sessions at once

A reader can follow everything it launched or owns, or select by host, label or
status, across the fleet through the hub or on the local host only.

### FMON-AREQ3: Every need that stops a session is an event

A session waiting for input (question, approval, menu), stopped on a
provider/proxy/account error (including a usage-limit menu), idle after reporting
done, exited or crashed, stalled, with dead sub-agents or background runs, and a
host-level problem each reach the reader with a reason it can act on.

### FMON-AREQ4: At-least-once, deduplicated, never silent (author proposal)

Across reader, daemon, hub and network failures a reader loses no event, a repeat
is recognizable as a repeat, and when completeness cannot be guaranteed the stream
says so in-band. An unreachable source never looks like a quiet fleet.

### FMON-AREQ5: What needs a reply is a state, not a history

A reader that attaches, joins a session to its selection, or lost its place can
learn what needs something now without replaying history.

### FMON-AREQ6: An event leads to the session

From an event, on any host, the reader can show, read the logs of, prompt
(including answering a modal menu) and attach to the session by an id that means
the same session everywhere.

### FMON-AREQ7: No reading of terminals by the reader (author proposal)

Detecting a session's state does not require the reader to poll a multiplexer pane.

### FMON-AREQ8: Cheap to read (author proposal)

A line is one self-contained event in a stable format. A reader is woken only by
events that change what it should do next; one fault touching many sessions does
not wake it once per session.

### FMON-AREQ9: One CLI vocabulary

Selection, ids, `--server`, `--since` and `--json` mean the same in
`ah agent monitor`, `ah session` and `ah inbox`; no flag lacks a stated purpose.

### FMON-AREQ10: Events stay data; the hub's knowledge grows only as listed (author proposal)

Events are data, never instructions. Relaying discloses to the hub only what
§ Privacy lists, as an explicit amendment of the withheld-fields rule of
[Auto-Daemonization.md](Auto-Daemonization.md) § Daemon as local proxy, item 6.

## Design

### Vocabulary

| Term          | Meaning                                                                                                                                                             |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **owner**     | A name on a session: the manager or campaign accountable for it. Stored as typed, plus the session id it resolved to at launch when the name was an alias or id.    |
| **label**     | A `key[=value]` pair on a session, for selection.                                                                                                                   |
| **selector**  | The shared flag set that picks sessions (§ The selector flags).                                                                                                     |
| **attention** | The per-session state the substrate derives (§ Attention).                                                                                                          |
| **feed**      | A server's append-only, totally ordered log of admitted events, with a `feed_id` and a `seq`; the local daemon serves one for its own sessions.                     |
| **reader**    | A named consumer with a stored position (default name: the session id, else `default`).                                                                             |
| **epoch**     | A session's registration generation at its origin; a session re-registered on another host or restarted from scratch starts a new epoch, so its ids restart safely. |

### Ownership and labels

`ah session new` and every launcher sharing its options accept
`--owner <NAME>` and `--label <KEY[=VALUE]>` (repeatable). Resolution, first match
wins:

1. the flag;
2. `AH_OWNER` / `AH_LABELS` (comma-separated `key[=value]`) in the environment of
   the launch. They exist because a launcher that cannot add `ah` flags can still
   set an environment variable, and the value must survive `ssh` and a multiplexer
   re-exec. The launch **consumes** them: they are not exported into the agent's
   environment, so a manager's own `AH_OWNER` is never inherited by the sessions
   it launches by accident;
3. **inheritance**: the owner of the session that launched it (`AH_SESSION_ID` or
   `AH_NOTIFY_SESSION_ID`) when it has one, else that session; labels merge, the
   child's winning;
4. none.

A manager `main` that launches `w` with `--owner main` owns `w`; the reviewers `w`
launches inherit owner `main`, and `w` is also their launcher. `--owner main`
selects the campaign; `--launched-by w` the structural subset. If `main` itself has
owner `ops` and launches `w` with no flag, `w`'s owner is `ops` (rule 3), and
`--owner main` still reaches `w` through the transitive launcher rule. An alias
that is re-pointed to a replacement session (rolling restart,
[Manager-Agent.md](Manager-Agent.md) FM-AREQ24) keeps its sessions: owner names are
matched as typed.

**Membership has one definition, used everywhere** (selector, default scope, snapshot): session S is _mine_ when S's owner, as typed, equals my alias or my id, or when S was launched by me, transitively. Matching is by the name as typed (an alias follows its re-pointed session; an id does not, so owners should be given as aliases). An alias is unique per server.

**Who may set it.** `--owner` and `AH_OWNER` may name only a session the caller owns or drives, or the caller's own alias or id; `ah session label` needs driver permission on the session and the same rule for the new owner. Otherwise any launcher could put sessions into another manager's stream. A re-own sends `session.reowned` to the previous and the new owner, regardless of `--include-info`. Whether a session visible through both owner and launcher is delivered to each is yes: each reader has its own position (D14).

`ah session label <ID> [--owner] [--label] [--unlabel]` edits the record afterwards, recorded with caller and time. "Owner" here is the accountable manager, unrelated to the session participant role of that name.

Serves: FMON-AREQ1, FMON-AREQ2.

### The selector flags

One table, identical on `ah session list`, `ah inbox list|watch` and
`ah agent monitor`:

| Flag                        | Selects                                                                                                                          | Purpose                                              |
| --------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| `--owner <NAME>`            | owner is NAME, or NAME's session launched it, transitively                                                                       | everything I launched or own                         |
| `--launched-by <ALIAS\|ID>` | structural descendants only (existing flag)                                                                                      | one sub-tree                                         |
| `--host <NAME>`             | host name matches (globs; repeatable, OR)                                                                                        | a host problem, a host going down                    |
| `--label <KEY[=VALUE]>`     | has the label (repeatable, AND)                                                                                                  | a campaign across owners                             |
| `--status <STATUS>`         | lifecycle status as `ah session list --status`, **at the time of the event** so `ended` events of formerly running sessions pass | drop ended sessions from a list; follow running ones |

Different flags combine with AND. Membership is live. `ah session list` alone also
has `--actionable` (only sessions whose attention is actionable); `monitor`'s
default already is.

**Selection changes.** When a session _enters_ a reader's selection (launched,
re-owned to it, a label added) and its attention is actionable, the stream emits
an `attention.snapshot` line for it, so an edge fired before it joined is not
lost. When it _leaves_ by re-ownership, the previous owner gets a `session.reowned`
line regardless of `--include-info`.

Serves: FMON-AREQ2, FMON-AREQ5, FMON-AREQ9.

### Attention

```json
{ "state": "input", "reason": "menu", "since": "2026-11-03T11:03:22Z", "actionable": true }
```

| `state`    | Means                                           | `reason`                                                                                                       | Detected by (§ Detectors)    |
| ---------- | ----------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| `ended`    | Terminal                                        | `completed`, `failed`, `crashed`, `killed`, `lost`                                                             | lifecycle, reconciliation    |
| `host`     | Its host has a problem that will stop it        | `disk_low`, `daemon_restarted`, `terminal_host_gone`, `other`                                                  | daemon self-checks           |
| `unknown`  | Its source is unreachable                       | `source_unreachable`                                                                                           | hub                          |
| `input`    | Waiting for a reply it cannot get itself        | `question`, `approval`, `menu`, `trust`, `login_prompt`                                                        | inbox item, hook, recognizer |
| `provider` | Halted on a provider, proxy or account error    | `proxy_tunnel`, `usage_limit`, `logged_out`, `auth`, `overloaded`, `network`, `other`; `resumes_at` when known | proxy, recognizer            |
| `stalled`  | Not progressing                                 | `command`, `thinking`, `loop`                                                                                  | Anti-Halting detectors       |
| `degraded` | Working, but sub-agents or background runs died | `children_lost`, `background_lost`; `count`                                                                    | session tree                 |
| `idle`     | Turn ended, nothing pending, for `idle_after`   | `done_reported`, `no_report`                                                                                   | turn-end signal              |
| `ok`       | Working                                         | —                                                                                                              | —                            |

Rows are in **precedence order**: the first that holds is the primary state, and
the other conditions that hold are listed in `also`. `reason` `other` carries no
free text. Overlaps are fixed, not left to the order: a prompt screen the
classifier recognises as a provider matter (a usage-limit menu, a login screen) is
`provider` with `menu: true`, not `input`; `host` and `unknown` never hide a live
prompt, they appear in `also` while a prompt is open. `unknown` replaces a
previously known state once the session's source has been silent for
`source_timeout`, so a session that was `input` when its host died stops showing
`input`. Whenever the state is `input`, or `provider` with `menu: true`, attention
carries a `prompt_id`, an opaque value that changes for every new prompt screen,
even when state and reason do not.

`actionable` is true for every state but `ok`. Every actionable state becomes
non-actionable when acknowledged with `ah session ack` (permission: driver or
owner), which records that the session's current state was handled (session-level,
stored at the origin and relayed, not per reader; D6); any change of state, or
`prompt_id`, clears it. `attention` appears as `activity.attention`
in the session wire object on every server, so `ah session list|show --json` agree
with the stream; `awaiting_input` stays and equals `state == input`.

Serves: FMON-AREQ3, FMON-AREQ5.

### Detectors

Admission is by detector (§ "Keeping the bar high" of the channel spec). Honest
status of each:

| Kind                                                                                                        | Attention         | Detected by                                                                                                                                                                                                                                                                                      | Status     |
| ----------------------------------------------------------------------------------------------------------- | ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------- |
| `session.awaiting_input`                                                                                    | `input`           | an inbox item entering; hook-sourced when the agent has a hook, else a screen recognizer, labelled heuristic in `awaiting_input_source`                                                                                                                                                          | ☐          |
| `session.provider_blocked`                                                                                  | `provider`        | the Active Proxy classifying upstream responses (401/403, 429 with a limit body and its reset time, 5xx/overload) and the recognizer registry for what the proxy cannot see (proxy tunnel failure banner, usage-limit menu, login screen)                                                        | ☐          |
| `session.idle`                                                                                              | `idle`            | the agent's turn-complete signal (hook or recorded turn end), no open inbox item, no running sub-session or `auto_background` command, held `idle_after`; `done_reported` when the report states `outcome: done`. An agent with no such signal gets a PTY-quiescence heuristic, labelled as such | ☐          |
| `session.finished`                                                                                          | `ended`           | terminal state; gains `outcome`, `abnormal`                                                                                                                                                                                                                                                      | ✓ (extend) |
| `session.lost`                                                                                              | `ended/lost`      | reconciliation ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §4) finding the agent process gone with no recorded exit                                                                                                                                                            | ☐          |
| `session.children_lost`                                                                                     | `degraded`        | a child session or background run reaching failed/vanished while its parent runs (`ah session tree --observed`, `ah agent list-background`)                                                                                                                                                      | ☐          |
| `stall.concluded`, `thinking.stall`, `loop.detected`                                                        | `stalled`         | existing detectors                                                                                                                                                                                                                                                                               | ✓          |
| `safety.prompt.parked`                                                                                      | `input/approval`  | existing recognizer                                                                                                                                                                                                                                                                              | ✓          |
| `process.timeout`                                                                                           | `stalled/command` | existing                                                                                                                                                                                                                                                                                         | ✓          |
| `session.slow`, `issue.confirmed`, `manager.corrected`, `workflow.milestone_landed`, other registered kinds | none              | existing; delivered unchanged on the own queue, and on the fleet stream only with `--include-info`                                                                                                                                                                                               | ✓          |
| `host.problem`                                                                                              | `host`            | daemon self-checks: free space of volumes sessions use below `disk_low`; a daemon restart that orphaned sessions; the process that hosts a session's terminal gone (not a multiplexer probe: the daemon supervises that process)                                                                 | ☐          |
| `host.unreachable`, `host.recovered`                                                                        | `unknown`         | the **hub**, when a host's daemon channel is silent for `source_timeout` without a clean deregistration (a dead daemon cannot report its own death)                                                                                                                                              | ☐          |
| `session.reowned`                                                                                           | none              | `ah session label --owner`                                                                                                                                                                                                                                                                       | ☐          |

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
  "ts": "2026-11-03T11:03:22Z",
  "kind": "session.awaiting_input",
  "severity": "warning",
  "source": "executor:host-a",
  "session": {
    "id": "ses_01JD8Z…",
    "alias": "@worker-1",
    "host": "host-a",
    "server": "hub",
    "owner": "main",
    "labels": { "campaign": "alpha" }
  },
  "attention": { "state": "input", "reason": "menu", "since": "…", "actionable": true },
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
  `session.children_lost`, `session.lost`, `host.*`, `session.reowned`) are written
  to the attention journal and the feed **only**: never to the subject's own queue,
  hook or proxy note, so a worker is not woken by its own idleness. Existing kinds
  keep their recipients and are additionally relayed to the feed.
- **Identity.** An event's key is `queue` + `epoch` + `id`. `cursor` is opaque.
  The own-queue part and the fleet part of one reader report the keys they deliver
  to the same dedup state, so a same-host child's `session.finished` reaches a
  manager once, not once per part.
- **Epoch.** Assigned by the server the session registers with (the local daemon for
  the local feed) at each registration. When a session re-registers (moves host,
  restarts from scratch) the previous registrant's undrained outbox is still
  accepted for `source_timeout` x 10, so nothing is lost across the move.
- **Dedup.** Per (queue, epoch) the reader's daemon keeps a delivered prefix and the
  delivered ids above it, and drops an event whose key it holds. A late event with a
  lower id than one already delivered is **delivered**. Ids this reader will never
  see (not selected, informational, folded, dropped on overflow) would stall the
  prefix, so the origin and hub emit a `settled_through` watermark per (queue,
  epoch) that advances it; the set is bounded to 10 000 keys, past which the reader
  gets `feed.gap` and a snapshot rather than unbounded state.
- **Host events.** `host.*` events are about no session. Their schema is `{kind,
host, affects: {count, ids}, hseq}`; the key is `host` + hub epoch + `hseq`, a
  sequence the hub (or, for `host.problem`, the host's daemon) assigns.
- **Ordering.** Within a queue, `id`. Across queues and sources there is **no**
  order: lines appear in the order the reader's daemon received them. `ts` is the
  origin's clock, and a drained outbox event is `late: true`. Nothing infers
  causality from `ts`.
- **Cursor.** A line's `cursor` encodes the positions of **every** source at that
  line (a vector of source to `seq`), so resuming from any line is sound.
- Retraction and supersession are the channel spec's; the line format marks them.

### Cost control

By default a fleet-scope stream delivers events that enter or change an actionable
state, their retractions, and control lines; the own-queue part of the default
stream is unfiltered as today. `--include-info` adds the rest.

Folding is **presentation only**: it never changes which keys count as delivered.
Events of one session within two seconds fold into the last one _of the same kind_
(a different kind is never folded away). When at least `burst_fold` sessions of one
host would each produce a line while a `host.problem` or `host.unreachable` for that
host is open, one host line with `affects` (count and ids) is printed instead; the
casualties' keys count as delivered and their state stays in the snapshot. Folding is also per **source**: a `source.degraded` subsumes the `unknown` transitions it causes into that one line (with a count), and recovery is one line too, so a hub outage never wakes the reader once per session.

Serves: FMON-AREQ8.

### Snapshot

`feed.snapshot` begin, one `attention.snapshot` line per selected actionable
session, `feed.snapshot` end. It is the level the edges lead to and replaces
history on first attach, after a gap, and for a session joining the selection. It
is computed from per-session attention, which the relay carries as a level-triggered
upsert, so it is correct even when retention dropped the events behind it.
`--snapshot` prints it and exits. In `--format line` it is collapsed to one
`AH-CTL … snapshot` line giving the count per state and the `follow_up`
`ah session list --actionable <selector>`, so a restart does not wake the reader once
per session.

Serves: FMON-AREQ5, FMON-AREQ8.

### Architecture and data flow

```text
 host A                           hub                          reader's host
 ┌───────────────────────┐        ┌──────────────────────┐     ┌──────────────────────────┐
 │ session queues (truth)│        │ feed: seq, feed_id   │     │ local daemon             │
 │ detectors ─▶ attention│─relay─▶│ attention per session│─SSE▶│  merge(local feed,       │─▶ ah agent
 │ outbox (durable)      │◀─acks──│ host.unreachable     │     │   hub feed minus own)    │   monitor
 └───────────────────────┘        └──────────────────────┘     │  + reader positions      │
 host B … same                                                  └──────────────────────────┘
```

1. **Origin.** Per-session queues and ids on the session's host stay the source of
   truth. Attention is updated in the same transaction that publishes the event.
2. **Relay.** A daemon copies admitted events and attention upserts of the sessions
   it registered with a hub into a durable **outbox** and sends them over its
   existing hub connection ([Auto-Daemonization.md](Auto-Daemonization.md) § AHR
   streaming upstream), deleting a row on the hub's acknowledgement. An outage only
   grows the outbox; on overflow it drops the oldest non-actionable rows and relays
   a `feed.gap` for the session. On a clean shutdown the daemon deregisters.
3. **Hub feed.** The hub appends each event (assigning `seq`) and keeps the latest
   attention per session. It **accepts events and attention for a session only from
   the daemon that registered it** and rejects a mismatch, so one daemon cannot
   preempt by dedup or forge another's session. It serves `GET /api/v1/feed/events`
   (SSE, `Last-Event-ID`/`since`, selector as query parameters) and `GET
/api/v1/feed/attention`, authorized from session records and the caller's own
   user (and organization where the server grants org-wide read), never from the
   event. `ah session list` reads the same attention. The hub owns
   `host.unreachable`.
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
   authentication) and limited to sessions the caller owns; this spec requires it
   (§ Dependencies). Where it is absent the command fails **in-band** naming what
   is missing and keeps streaming the own queue; it never silently narrows.

**Resumption.** With a stored position the command continues. A first attach
receives the snapshot, then live events. `--since start` replays the retained feed;
`--since now` skips the snapshot; `--since <cursor>` resumes from a cursor a JSON
line carried; a cursor from another feed or older than retention yields `feed.gap`
and a snapshot, never a silent skip. `--until-event` commits its position at the
**next** invocation's start, not on printing, so an agent that died before reading
the output sees the event again.

**Failure behaviour.**

| Failure                                  | Reader sees                                                                                                                                                    |
| ---------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Hub unreachable from the reader's daemon | `source.degraded` once; local sessions keep flowing; hub-sourced sessions become `unknown` after `source_timeout`; on return, replay from position, retraction |
| Hub unreachable from host A              | after `source_timeout` the hub raises `host.unreachable` for A's sessions; on reconnect the outbox drains (`late`) and `host.recovered` follows                |
| Host A down, daemon killed               | `host.unreachable`; sessions `unknown`                                                                                                                         |
| Host A shut down cleanly                 | deregistration: its sessions are `ended` or `unknown/deregistered` without an alarm                                                                            |
| Hub database replaced                    | new `feed_id`: `feed.gap`, snapshot                                                                                                                            |
| Local daemon down and cannot start       | exit 75 with a stderr message; a harness that supervises the process sees the exit                                                                             |
| Reader killed and restarted              | resumes from its position; repeats only inside the write-to-store window, and they are recognizable                                                            |
| Session not registered with any hub      | visible only on its own host's local feed (§ Dependencies)                                                                                                     |

No step reads a multiplexer. Recognizers read the recorded PTY stream and proxy
traffic the daemon already holds.

Serves: FMON-AREQ4, FMON-AREQ7.

### Privacy

Relayed to the hub, beyond what item 6 lists today: the session's `owner`, `labels`
and alias, `attention` (state, reason, `since`, `resumes_at`), and the event
`kind`, `severity` and a `summary` composed from substrate templates
(`trust: substrate`). Owner and labels are operator-chosen free text; the operator
should treat them as visible to the hub. Text the agent or its screen produced
(`trust: external`) is never relayed; `follow_up` fetches it from the origin through
the daemon channel and fails with `origin_unreachable` while it cannot. This amends
Auto-Daemonization item 6 and is conditional on D4.

Serves: FMON-AREQ10.

### The command

```text
ah agent monitor [SELECTOR] [--session <ID>...] [--local | --server <NAME|URL>]
                 [--name <READER>] [--since <CURSOR|start|now>]
                 [--snapshot | --until-event] [--include-info]
                 [--format json|line] [--database <PATH>]
```

| Flag                           | Purpose                                                                                                                                                                        |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| selector flags                 | § The selector flags                                                                                                                                                           |
| `--session <ID>` (repeatable)  | Exactly these sessions (id, prefix, `@alias`). One id and nothing else is today's command: its `--since <event-id>` and exit-at-end                                            |
| `--local`                      | This host's sessions only, never contacting a server                                                                                                                           |
| `--server <NAME\|URL>`         | One server's feed, resolved as for `ah session --server`; default: the federated view                                                                                          |
| `--name <READER>`              | Name the stored position; two readers of one scope (a stream and a scheduled wake) need two names                                                                              |
| `--since <CURSOR\|start\|now>` | Override the stored position. A bare integer is an **own-queue event id** (so existing re-arm instructions keep working) and is refused with a selector or several `--session` |
| `--snapshot`                   | Print the actionable set, exit 0: for agents that wake on a timer                                                                                                              |
| `--until-event`                | Print the next event or batch, exit 0: the blocking form for a background command whose exit wakes its caller                                                                  |
| `--include-info`               | Also deliver non-actionable events                                                                                                                                             |
| `--format json\|line`          | `json` (default, as today) or § Line format                                                                                                                                    |
| `--database <PATH>`            | As today; single `--session` on this host only, refused with a fleet scope                                                                                                     |

(`--scope` of [Manager-Agent.md](Manager-Agent.md) FM-AREQ23 filters Manager Journal
entries, a different thing; the selector uses other names so the two never collide.)

**Default scope.** With no selector and no `--session`, **or** with a lone
`--session` naming the caller's own session (`AH_SESSION_ID`; `--database` then
only locates the own queue): inside a session, the **own** queue (today's
behaviour, including the `monitor` presence heartbeat and proxy-note
de-duplication, still keyed `monitor` for that part, and `--since <int>` applying
to it) **merged with** `--owner <my alias, else id>`; outside a session,
`AH_OWNER` if set, else the command **refuses**, listing the options. The lone
own-`--session` form is what the proxy bootstrap and re-arm commands already run
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § The bound
command), so they need no change and the monitor they start becomes a manager's
fleet monitor the moment it owns a session. The process evaluates ownership
continuously, also while it owns nothing. `--name` and the stored position apply
to the fleet part only. A session that owns nothing sees today's stream. The
default scope ends when the own session ends, as today.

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

Serves: FMON-AREQ1, FMON-AREQ9.

### Line format

For harnesses that wake on each stdout line (Claude Code's Monitor tool) and agents
that read text. Stable, prefix-greppable, one event per line:

```text
AH <ts> <severity> <state>/<reason> <session-id> <alias|-> <host>: <summary> -> <follow_up>
AH-CTL <ts> <kind> <detail>
```

```text
AH 2026-11-03T11:03:22Z warning input/menu ses_01JD8Z4C… @worker-1 host-a: waiting on a menu with 3 options -> ah session show ses_01JD8Z4C…
AH-CTL 2026-11-03T11:09:00Z source.degraded hub unreachable since 11:08:30Z; local sessions only
```

- The session id and `server` are printed in full (JSON and line agree) and only if they match `[A-Za-z0-9._:-]+` (else the line is dropped and counted in a `source.degraded` detail), since `follow_up` is built from them and an agent may run it.
- A line whose event supersedes an earlier one is prefixed `AH~` for a retraction (the earlier need is over) and `AH=` for a replacement (it still holds, restated); `late` events carry a trailing `[late]`. `AH-CTL` lines carry a `follow_up` where one exists.
- `alias` and `host` are printed only if they match `[A-Za-z0-9._@-]+` (else `?`);
  `summary` is substrate-templated and contains no `trust: external` text and no
  `reason: other` text. Control characters are escaped. A line is data, never an
  instruction.
- At most 400 characters: when over, the **summary** is truncated (marked `…`); the
  ids and `follow_up` never are.

### One-liners

| Harness                                           | Command                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code in Agent Harbor                       | Nothing: the bootstrapped monitor covers owned sessions. By hand: Monitor tool, `ah agent monitor --format line`, persistent                                                                                                                                                                                                                 |
| Claude Code outside Agent Harbor                  | Launch the sessions it manages with `AH_OWNER=<name>` in their environment; Monitor tool, `ah agent monitor --owner <name> --format line`                                                                                                                                                                                                    |
| Hook-delivered agents (Codex, Gemini CLI, Cline…) | Nothing: `ah agent notification-hook` drains the same scope as reader `hook:<session>`, and defers to an attached monitor stream of that session by its presence record (fleet notices are a distinct projection added to the hook with a protocol bump, since the drain notice refuses unknown keys; the hook needs the same sandbox route) |
| Any agent with a background-command facility      | Background command `ah agent monitor --owner <name> --until-event --format line`; its exit wakes the agent, which re-runs it                                                                                                                                                                                                                 |
| Any agent with a scheduler                        | Each wake: `ah agent monitor --owner <name> --snapshot --format line`                                                                                                                                                                                                                                                                        |

Serves: FMON-AREQ1.

### Acting on events

Every line carries the session's full server id and host; session commands on that
id route through the local daemon to the right host
([CLI/session.md](CLI/session.md#ah-session-list)).

| Attention                       | `follow_up`                       | Then                                                                                                              |
| ------------------------------- | --------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `input`, `provider` with a menu | `ah session show <id>`            | text: `ah session prompt <id> "<text>"`; menu or approval: `ah session prompt <id> --keys … --expect <prompt_id>` |
| `provider`                      | `ah session show <id>`            | prompt to resume after the cause clears                                                                           |
| `stalled`                       | `ah agent evidence show <bundle>` | `ah session logs <id> --tail`, `ah agent kill`                                                                    |
| `idle`, `ended`                 | `ah session report <id>`          | new work via `ah session prompt`, or `ah session ack <id>`                                                        |
| `degraded`                      | `ah session tree <id> --observed` |                                                                                                                   |
| `host`, `unknown`               | `ah executor show <host>`         |                                                                                                                   |

`ah session attach <id>` works for a person at any time. A text prompt cannot
dismiss a modal menu, so:

```text
ah session prompt <SESSION_ID> --keys <KEY>... --expect <PROMPT_ID> [--force]
```

`--keys` takes `Enter Up Down Left Right Escape Tab Space` or a single printable
character. `--expect` is the `attention.prompt_id` the manager read: the keys are
sent only if the session still shows that prompt (state `input`, or `provider` with
`menu: true`), whatever `host` or `unknown` also holds, so keys aimed at one menu
cannot land on the next screen, even one that appears in the same second.
`--force` skips both checks. Driver permission is required and the keys are recorded
with the caller in the session history.

Serves: FMON-AREQ6.

### Configuration

```toml
[monitor]
idle_after     = "10m"   # idle becomes actionable after this
source_timeout = "90s"   # silence after which a host or feed is unknown
burst_fold     = 5       # sessions of one host folded into one host line
disk_low       = "5GiB"  # host.problem threshold per session volume
retention      = "7d"    # hub feed retention (also 200k events)
```

### Dependencies and amendments

Depends on, without duplicating: the hub carrying every running session with its
host and a label
([issue](../issues/2026-10-27-a-session-launched-directly-on-a-fleet-host-never-reaches-the-fleet-hub.org),
[issue](../issues/2026-11-02-a-direct-session-on-the-hub-has-no-label-without-description-and-no-branch-or-commit.org)
and the hub-session-identity work); aliases
([CLI/session.md](CLI/session.md#planned-changes-session-aliases-descriptions-and-questions))
as how a manager is named (until they ship, its id); and the capability-token daemon
route of § Architecture, point 5, which does not exist today.

**Pending amendments** (not yet made, each needed before implementation): REST `/api/v1/feed/*` and the launch API fields for owner and labels in `REST-Service/API.md` (a launch placed through the hub cannot rely on `AH_OWNER`); a daemon-channel operation for sending keys; the capability-token route in `Sensitive-Data-Sources.md`; the withheld-fields amendment of `Auto-Daemonization.md` item 6; the full synopsis of `ah agent monitor` in the channel spec; hook protocol bump; new kinds in the Triggers table's immediate list.

Amendments made with this draft, all marked draft: the channel spec (many-session
form; new kinds; an owner on another host is reached by the feed, since a queue
lives in one host's database), `CLI/session.md` (launch flags, selectors,
`attention`, `label`, `ack`, `prompt --keys`), `CLI/inbox.md` (selectors),
`Manager-Agent.md` (FM-AREQ16 and the Triggers table).

## Open Decisions

Each is the operator's; the draft implements the recommendation.

**D1. Ownership model.** (a) A free-text `owner` plus labels on the record,
inherited, set by flag or `AH_OWNER` _(recommended: a launcher that cannot add flags
still labels sessions, and the hub can select on it)_. (b) Structural
`--launched-by` only: no new fields, but a campaign launched by a script from
outside any session has no owner. (c) Membership tables on the hub: central, but a
second source of truth.

**D2. Command home and default scope.** (a) Extend `ah agent monitor`; the no-flag
default inside a session is own queue + owned sessions _(recommended: one command,
one-liner unchanged, the bootstrap needs no change)_. (b) Same command, fleet scope
only with a flag: no behaviour change, but a manager must configure it (fails
FMON-AREQ1). (c) A new `ah fleet watch`: clean separation, a second command to
document for every agent.

**D3. Default output format.** (a) `json` stays default, one-liners pass
`--format line` _(recommended: nothing that parses today breaks)_. (b) `line`
whenever the scope exceeds the own queue. (c) `line` always.

**D4. What crosses to the hub.** (a) Only § Privacy's list, substrate-templated
text, the rest on demand from the origin _(recommended)_. (b) Also screen/question
excerpts on a single-user hub the operator owns, never on a multi-tenant one.
(c) A per-hub setting. (d) Nothing beyond today's item 6: then owner/labels/attention
are not relayed and fleet-wide selection is impossible (fails FMON-AREQ2).

**D5. Transport.** (a) Relay through the hub's existing connection with a durable
outbox _(recommended: no inbound ports, reuses auth)_. (b) The reader's daemon
connects to each host's daemon: no hub dependency, but needs reachability and
credentials between every pair of hosts.

**D6. Acknowledgement.** (a) `ah session ack` as above _(recommended: without it
finished sessions fill every snapshot)_. (b) No ack.

**D7. Answering modal menus.** (a) Include `prompt --keys --expect <prompt_id>` here
_(recommended: finding a menu without being able to answer it only moves the manual
step)_. (b) Specify it separately.

**D8. Burst folding.** (a) Fold at `burst_fold` sessions of a host with an open host
problem _(recommended)_. (b) Never fold. (c) Fold by owner too.

**D9. Idle after done.** (a) Actionable after `idle_after` until acknowledged
_(recommended: the signal to give more work or retire the session)_. (b)
Informational only.

**D10. Sessions outside Agent Harbor.** (a) Out of scope: launch them under Agent
Harbor _(recommended)_. (b) A transitional adapter classifying multiplexer panes:
brings back the polling and misreads this spec removes.

**D11. Retention.** (a) 7 days / 200k events _(recommended)_. (b) Session lifetime
plus a day. (c) Unbounded. The snapshot makes any value safe; this is cost only.

**D12. Proposed numbers.** `idle_after` 10m, `source_timeout` 90s, `burst_fold` 5,
the 2 s fold window, `disk_low` 5 GiB, the 400-character cap, exit status 75, the
attention precedence order and the reason vocabularies are the author's proposals,
not requirements: the operator may change any.

**D13. Who sees whose sessions.** (a) A reader sees its own user's sessions, plus
the organization's where the server already grants org-wide read _(recommended)_.
(b) Own user only. (c) Whole organization always.

**D14. Who may set owner, relabel and acknowledge; what readers share.** (a) Owner
may name only sessions the caller owns or drives; `label` and `ack` need driver or
owner permission; `ack` is per session; each reader has its own position
_(recommended)_. (b) Anyone may label; ack per reader. (c) Owner set only by the
server's administrator.

**D15. Flag names.** (a) Keep `--owner`, `--label`, `--host` as drafted
_(recommended: the words people use; `--owner` is unrelated to the participant
role of that name, `--label` takes KEY[=VALUE] unlike `session snapshot --label
<TEXT>`)_. (b) `--campaign` for owner, `--executor` for host (matches
`ah session attach`), `--tag` for labels.

**D16. Relation to the workspace feed.** (a) Separate feed for session attention;
the workspace feed (commits, plans, issues) is unchanged _(recommended: different
consumers, retention and cursors)_. (b) Fold session attention into the workspace
feed's one ordered log. The canonical Manager monitor of FM-AREQ23 (`--scope`, journal deltas) is a
different filter on the same command and merges into the same stream.

## Tests to add

Integration tests with real processes, SQLite and PTYs. The one fake is a scripted
agent TUI printing the screens the recognizers must classify, because real agents
cannot be driven into a usage limit or a proxy failure on demand; the test header
says so.

1. **Ownership:** flag > `AH_OWNER` > inherited > launcher > none through a real
   launch and an `ssh`-like env re-exec; `AH_OWNER` is consumed, not inherited by
   the agent's children; label merge; `ah session label` records caller and time
   and emits `session.reowned` to the previous owner despite the filter.
2. **Selector parity:** one fixture fleet; the five selectors choose the same sessions in `ah session list` and in `ah agent monitor --snapshot --include-info`, and the sessions of the items `ah inbox list` returns are a subset of them. `--status` is evaluated at event time on a stream and at call time in `list`/`--snapshot`; a test pins both, and the `ended` event of a formerly running session passes a `--status running` stream.
3. **Selection change:** a session already in `input` that is re-owned or labelled
   into a selection produces an `attention.snapshot` line.
4. **Attention table:** from recorded screen fixtures per agent version (question,
   approval, menu, trust, login, usage-limit menu, proxy-tunnel banner, a dim
   suggested prompt that must _not_ read as input, idle after done, idle with a
   running background command that must _not_ read as idle, crash) and proxy
   responses (401, 429 with and without reset, 5xx); precedence; `unknown` replacing
   a stale `input`; ack and its clearing.
5. **Relay under outage (property test):** two daemons and a hub, random kills and
   restores; every emitted key is delivered at least once and every repeat shares
   its key; a late lower id is delivered, not dropped; a daemon posting for a
   session it did not register is rejected.
6. **Resume (property test):** kill the reader at random points, including between
   write and position store and, for `--until-event`, before the output is read:
   no loss; repeats recognizable.
7. **Gaps:** wiped hub database, cursor older than retention, cursor from another
   feed: each yields `feed.gap` then a snapshot.
8. **Snapshot equals level** after random event sequences, against `ah session list
--json`.
9. **Host faults:** SIGKILL a daemon → `host.unreachable` within `source_timeout`,
   sessions `unknown`; restart → `host.recovered`, drained outbox; clean shutdown →
   no alarm; full test volume → `host.problem/disk_low`; burst folding emits one
   line and never folds a differing kind.
10. **Zero setup:** a session started with no flags that launches an owned worker
    gets the worker's `input` line without restarting its monitor; the monitor's
    `monitor` presence and note de-duplication still hold; a session owning nothing
    gets a stream byte-identical to today's; `--since <int>` still works in the
    default scope.
11. **Sandbox:** a sandboxed manager reaches owned sessions only through the
    capability-token route and gets an in-band error, not a silent narrowing, where
    the route is absent.
12. **Line format:** golden lines; an alias with newlines, ANSI escapes or an
    instruction-like sentence prints `?`; a 10 KB summary keeps ids and `follow_up`;
    snapshot collapses to one line.
13. **Tenancy and privacy:** a reader cannot select or learn of others' sessions per
    D13; no `trust: external` text reaches the hub.
14. **Cross-host action:** event on host A, `show|logs|prompt|attach` from host B by
    the id in the line; `prompt --keys --expect <prompt_id>` dismisses a modal in the scripted
    TUI and is refused when the screen changed (stale `prompt_id`).
15. **Refusals:** no selector outside a session lists the options; `--database` with
    a fleet scope; a bare integer `--since` with a selector.

## Implementation gap

Everything above is unimplemented. The first slice making the common case work:
ownership fields and `AH_OWNER`, the local feed and merge in the daemon, the default
scope, `session.awaiting_input` and `session.finished` attention, `--format line`.
The hub relay and hub-side checks, provider and idle detectors, host events, the
sandbox route and `--keys` follow.

## Cross-links

- [Agent-Notification-Channel.md](Agent-Notification-Channel.md) — queue, event shape, delivery policy.
- [Notification-Routing.md](Notification-Routing.md) — the router the queue is a sink of.
- [Manager-Agent.md](Manager-Agent.md) — FM-AREQ16, FM-AREQ23, Triggers.
- [Inbox-Prioritization.md](Inbox-Prioritization.md), [CLI/inbox.md](CLI/inbox.md) — the inbox this reuses.
- [CLI/session.md](CLI/session.md) — session commands and ids.
- [Auto-Daemonization.md](Auto-Daemonization.md) — daemon, hub connection, withheld fields.
- [Agent-Session-Supervision.md](Agent-Session-Supervision.md) — reconciliation that detects lost sessions.
- [Agent-Anti-Halting.md](Agent-Anti-Halting.md) — stall detectors.
- [Workspace-Feed.md](Workspace-Feed.md) — the other feed (workspace activity); see D16.
