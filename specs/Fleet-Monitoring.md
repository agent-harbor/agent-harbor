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
  local sessions with the hub feed for each attached monitor. Monitors are
  independent and keep no stored position: a restarted monitor recovers the
  actionable set on attach and resumes exactly with `--since <cursor>`.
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
access rules are the administrator's organization configuration, on top of team
membership; deriving them from a VCS forge is commercial-platform work and not part
of this open spec. The spec defines the decision seam and extends the existing
team and org-role model (§ Session visibility).

### FMON-AREQ17: An ended session is not gone (operator, 2026-11-04)

A session that ended with `outcome: done` can still be resurrected. It is cleared
from the standard UX views after a while, its resources may be cleaned up after some
additional delay, and its AHR recordings persist even longer. The delays and their
names are author proposals (D3).

### FMON-AREQ18: A launcher sees what it launched (operator, 2026-11-04)

A reader always sees the sessions it launched, directly or transitively, whatever
their resource set (§ Session visibility, the launcher exception).

### FMON-AREQ19: The user controls whether agents may complete (operator, 2026-11-04)

The user controls whether **agents** may complete sessions, by a setting that applies
to calls made from inside a session (a capability-token or `AH_SESSION_ID` caller)
and not to a human user. The default is launcher-chain only, which the operator approved (§ Completing a session).

### FMON-AREQ20: Completion is a privilege in team workspaces (operator, 2026-11-04)

In a team workspace not every user may mark sessions complete. Completion is its own
request category, separate from driving a session, granted through the existing team
and org-role model ([Organizational-Context.md](Organizational-Context.md) request
categories, [Organizations-and-Teams.md](Organizations-and-Teams.md) team roles). The
category is `session.complete` (operator-approved name).

### FMON-AREQ21: Extend the team access model, do not invent one (operator, 2026-11-04)

Access control extends the existing team ACL specs: team membership gate, org-role
request-category grants scoped by `projects`, and the consent boundary for agents.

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

| Term                   | Meaning                                                                                                                                                                                                                                                                    |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **launcher**           | The session that started another (`launched_by`), recorded mechanically. "Mine" is: sessions I launched, transitively.                                                                                                                                                     |
| **executor**           | The machine-side daemon and runtime a session runs on, as in [Executor-Enrollment.md](Executor-Enrollment.md). Sessions record the executor they run on.                                                                                                                   |
| **selector**           | The shared flag set that picks sessions (§ The selector flags).                                                                                                                                                                                                            |
| **attention**          | The per-session state the substrate derives (§ Attention).                                                                                                                                                                                                                 |
| **focus**              | A group of event kinds a stream can be narrowed to (§ Focus).                                                                                                                                                                                                              |
| **feed**               | A server's ordered log of admitted events, with a `feed_id` and a `seq`; the local daemon serves one for its own sessions. An index over retained events, not a separate store (§ Resumption).                                                                             |
| **monitor**            | One running `ah agent monitor` process. Monitors are independent: any number may watch one scope, each receiving every event that matches its own scope, with no stored position.                                                                                          |
| **epoch**              | A session's registration generation at its origin; a session re-registered on another executor or restarted from scratch starts a new epoch, so its ids restart safely.                                                                                                    |
| **continuation**       | A new session, with its own id, registered as `continuesFrom` an ended one by `ah session resume --agent` ([CLI/session.md](CLI/session.md#ah-session-resume)). It has its own attention and epoch (§ Membership, § After a session ends).                                 |
| **incognito audience** | The one definition used everywhere: the **launcher chain** of an incognito session (the session that launched it and, transitively, those that launched that one, and the launching user) **and** anyone who may drive it (Drive: `task.steer` for the session's project). |

### Membership

Session S is _mine_ when I launched S, directly or through sessions I launched.
The launcher chain may pass through sessions the reader cannot see (§ Session
visibility): membership is computed on the full chain, and only the visible
members are delivered.

**What exists today, and what is assumed.** The relation is specified as the
`--launched-by` selector in [CLI/inbox.md](CLI/inbox.md) and
[CLI/session.md](CLI/session.md), both still proposals. The shipped code does not
record it as a session field that the REST contract carries: the only
`launched-by` in the crates is `AH_AGENT_LAUNCHED_BY`
(`crates/ah-command-trace-proto/src/agent_launch.rs`), a process-id marker for
telling an agent from its launch wrapper, and `parentSessionIds` (the serde name of
`parent_session_ids` in `crates/ah-rest-api-contract/src/types.rs` and `workflow.rs`)
links an imported sub-agent or fork to its parent, a different relation. This spec therefore
**assumes** that the session registration records the launching session's id
(taken from `AH_SESSION_ID` of the launching process, the same source the
notification channel uses for its recipient rules), and lists that as a pending
amendment (§ Dependencies).

**Rolling restart (assumption).** A manager that re-points its alias to a
replacement session ([Manager-Agent.md](Manager-Agent.md) FM-AREQ24) keeps the
sessions the previous session launched only if the replacement is recorded as the
**successor** of the retired session and the selector expands an alias to the whole
successor chain. FM-AREQ24 re-points the alias and retires the old session; it does
not record a successor, so this is a pending amendment to that requirement. Without
it, sessions launched by the retired manager are not "mine" of the replacement.

**Continuations.** `ah session resume --agent` registers a _continuation_: a new
session with a fresh id whose `continuesFrom` is the ended session (CLI/session.md
§ ah session resume, which also says the agent resumes in the original's working
directory). Author proposal (D3): the continuation's `launched_by` is **copied from
the original's**, so the launcher chain continues unbroken and a human who resumes a
worker does not take it from its manager; who ran the resume is recorded separately as
`resumed_by`. The continuation inherits the original's `incognito` flag (it can only
be narrowed further, never widened) and **starts with the original's resource set**
(its own exposures add to it), so it is visible to exactly the readers the original
was. A session is also _mine_ when its `continuesFrom` chain reaches a session that is
mine. An in-place resume of a paused or dormant session (no `--agent`) is the same
session and changes none of this. Copying `launched_by` and recording `resumed_by` are
pending amendments to the registration (§ Dependencies).

Membership has one definition, used by the selector, the default scope and the
snapshot. Monitors are independent, so a session visible to two monitors (a manager
and its parent) is delivered to each.

Serves: FMON-AREQ1, FMON-AREQ2, FMON-AREQ10.

### The selector flags

One table, identical on `ah session list`, `ah inbox list|watch` and
`ah agent monitor`:

| Flag                        | Selects                                                                                                                            | Purpose                                              |
| --------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| `--launched-by <ALIAS\|ID>` | sessions that session launched, directly or transitively (proposed in the inbox and session CLI specs)                             | everything a manager launched                        |
| `--executor <NAME\|ID>`     | sessions running on the executor (globs on names; repeatable, OR). Extends `ah session attach --executor <ID>`, which takes one id | an executor problem, an executor going down          |
| `--status <STATUS>`         | lifecycle status as `ah session list --status`, **at the time of the event**, so `ended` events of formerly running sessions pass  | drop ended sessions from a list; follow running ones |

`ah agent monitor` also takes `--session <ID>` (below). Different flags combine
with AND. Membership is live. `ah session list` alone also has `--actionable`
(only sessions whose attention is actionable); `monitor`'s default already is.
Selectors match only sessions the reader may see (§ Session visibility): an
executor name that hosts no visible session selects nothing, which is
indistinguishable from an executor that does not exist.

**Selection changes.** When a session _enters_ a reader's selection (launched, or
the reader's visibility of it begins, § Session visibility) and its attention is
actionable, the stream emits an `attention.snapshot` line for it, so an edge fired
before it joined is not lost.

Serves: FMON-AREQ2, FMON-AREQ5, FMON-AREQ9.

### Attention

```json
{
  "state": "input",
  "reason": "menu",
  "question": {
    "id": "q7",
    "kind": "choice",
    "options": [
      { "id": "a1", "label": "Yes" },
      { "id": "a2", "label": "No" },
      { "id": "a3", "label": "Skip" }
    ]
  },
  "since": "2026-11-04T11:03:22Z",
  "actionable": true,
  "also": [{ "state": "executor", "reason": "disk_low" }]
}
```

Fields beyond `state`, `reason`, `since` and `actionable` appear only when they
apply: `also` (the other conditions that hold, each `{state, reason}`); `menu: true`
(a `provider` state shown as a modal menu, which carries a `question`); `resumes_at`
(a `provider` reset time, when known); `count` (`degraded`: how many children or runs
were lost); `inbox` (`idle`: `{item, state: waiting|drafted, answer_at}`, below); and
`question` (below). A provider menu, for example:

```json
{
  "state": "provider",
  "reason": "usage_limit",
  "menu": true,
  "resumes_at": "2026-11-04T14:30:00Z",
  "question": {
    "id": "q9",
    "kind": "choice",
    "options": [
      { "id": "a5", "label": "Wait for reset" },
      { "id": "a6", "label": "Switch account" }
    ]
  },
  "since": "2026-11-04T11:03:22Z",
  "actionable": true
}
```

| `state`    | Means                                           | `reason`                                                                                                       | Detected by (§ Detectors)    |
| ---------- | ----------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| `ended`    | Terminal (see below for when it is actionable)  | `completed`, `failed`, `crashed`, `killed`, `lost`                                                             | lifecycle, reconciliation    |
| `executor` | Its executor has a problem that will stop it    | `disk_low`, `daemon_restarted`, `terminal_gone`, `other`                                                       | daemon self-checks           |
| `unknown`  | Its source is unreachable                       | `source_unreachable`                                                                                           | hub                          |
| `input`    | Waiting for a reply it cannot get itself        | `question`, `approval`, `menu`, `trust`, `login_prompt`                                                        | inbox item, hook, recognizer |
| `provider` | Halted on a provider, proxy or account error    | `proxy_tunnel`, `usage_limit`, `logged_out`, `auth`, `overloaded`, `network`, `other`; `resumes_at` when known | proxy, recognizer            |
| `stalled`  | Not progressing                                 | `command`, `thinking`, `loop`                                                                                  | Anti-Halting detectors       |
| `degraded` | Working, but sub-agents or background runs died | `children_lost`, `background_lost`; `count`                                                                    | session tree                 |
| `idle`     | Turn ended; an inbox item is open for it        | `done_reported`, `no_report`; `inbox` (below)                                                                  | the inbox item               |
| `ok`       | Working                                         | —                                                                                                              | —                            |

Rows are in **precedence order** with one stated exception, so the table and the
rule agree: the primary state is the first row that holds, **except** that
`executor` and `unknown` never displace a live prompt. While a prompt is open
(`input`, or `provider` with `menu: true`) it stays primary and `executor` or
`unknown` appear in `also`; once the prompt is gone they are primary. Every other
condition that holds is listed in `also`. `reason` `other` carries no free text.
A prompt screen the classifier recognises as a provider matter (a usage-limit
menu, a login screen) is `provider` with `menu: true`, not `input`. `unknown`
replaces a previously known state once the session's source has been silent for
`source_timeout`, so a session that was `input` when its executor died stops
showing `input`: a live prompt is one the source can currently confirm.

A transition into or out of a condition in `also` emits that condition's own
event when its kind needs a reply or is an alarm (`idle`, `input`,
`executor.problem`); other changes only update the stored level. Whenever the
state is `input`, or `provider` with `menu: true`,
attention carries a `question` record: its `id`, its `kind` and the offered `options`
(software-issued option ids with labels, § Acting on events). The question id is
opaque and different for every new question _instance_, even when state, reason and
the text on screen are equal (§ Acting on events, the question record); cursor
movement inside a menu does not make a new question. `kind` is `choice`, `confirm`,
`text` or `unrecognized`. A multi-select menu (boxes toggled, then submitted) is
`unrecognized` in the first slice (author proposal, D7), because every toggle changes
the option list. **Who sees the question.** `question.id`, `kind` and the number of
options go to every reader who may see the session. The option **labels** and the
question's text come from the agent's screen and can contain file contents, commands
or secrets, so they go only to readers who hold Drive (`task.steer`) for the session's
project; an observe-only reader's line carries `q=<id> kind=<kind> opts=<N>` and no
labels (author proposal, D2).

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

`actionable` is true for every state but `ok`, with one carve-out so a finished
campaign leaves the fleet quiet (author proposal, D3): an `ended` session whose
`reason` is `completed` with `outcome: done`, or `killed` (a deliberate stop), is
**not** actionable. It is reported once as an event and is absent from default
snapshots. The abnormal endings (`failed`, `crashed`, `lost`, and `completed` with
an outcome other than `done`) stay actionable until `ah session complete`
(§ Completing a session) or until the view-clearing delay passes (§ After a session
ends). An ended session is not gone: it stays resumable. A state otherwise stops
being actionable when its condition clears. A reader that wants the finished sessions
too asks `ah session list --status ended`.
`attention` appears as `activity.attention` in the session wire object on every
server, so `ah session list|show --json` agree with the stream; `awaiting_input`
stays and equals `state == input`.

Serves: FMON-AREQ3, FMON-AREQ5.

### Detectors

Admission is by detector (§ "Keeping the bar high" of the channel spec). Honest
status of each:

| Kind                                                                                                        | Attention                                  | Detected by                                                                                                                                                                                                                                                           | Status     |
| ----------------------------------------------------------------------------------------------------------- | ------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| `session.awaiting_input`                                                                                    | `input`                                    | an inbox item entering; hook-sourced when the agent has a hook, else a screen recognizer, labelled heuristic in `awaiting_input_source`                                                                                                                               | ☐          |
| `session.provider_blocked`                                                                                  | `provider`                                 | the Active Proxy classifying upstream responses (401/403, 429 with a limit body and its reset time, 5xx/overload) and the recognizer registry for what the proxy cannot see (proxy tunnel failure banner, usage-limit menu, login screen)                             | ☐          |
| `session.idle`                                                                                              | `idle`                                     | the inbox item for an ended turn entering ([Inbox-Prioritization.md](Inbox-Prioritization.md): "ended turn awaiting the user"); `done_reported` when the report states `outcome: done`. No timer of its own                                                           | ☐          |
| `session.finished`                                                                                          | `ended`                                    | terminal state; gains `outcome`, `abnormal`                                                                                                                                                                                                                           | ✓ (extend) |
| `session.lost`                                                                                              | `ended/lost`                               | reconciliation ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §4) finding the agent process gone with no recorded exit                                                                                                                                 | ☐          |
| `session.children_lost`                                                                                     | `degraded`                                 | a child session or background run reaching failed/vanished while its parent runs (`ah session tree --observed`, `ah agent list-background`)                                                                                                                           | ☐          |
| `stall.concluded`, `thinking.stall`, `loop.detected`                                                        | `stalled`                                  | existing detectors                                                                                                                                                                                                                                                    | ✓          |
| `safety.prompt.parked`                                                                                      | `input/approval`                           | existing recognizer                                                                                                                                                                                                                                                   | ✓          |
| `process.timeout`                                                                                           | `stalled/command`                          | existing                                                                                                                                                                                                                                                              | ✓          |
| `session.slow`, `issue.confirmed`, `manager.corrected`, `workflow.milestone_landed`, other registered kinds | none                                       | existing; delivered unchanged on the own queue, and on the fleet stream only with the `info` focus                                                                                                                                                                    | ✓          |
| `session.completed`                                                                                         | none                                       | `ah session complete`                                                                                                                                                                                                                                                 | ☐          |
| `session.resumed`                                                                                           | none (attention returns to its live level) | the existing lifecycle event `SessionResumed` ([Session-Lifecycle.md](Session-Lifecycle.md): a Dormant session left Dormant, in place, same id), already mirrored in the workspace feed ([Workspace-Feed.md](Workspace-Feed.md)); reused deliberately and not renamed | ✓ (relay)  |
| `session.continued`                                                                                         | the continuation's own level               | the registration of a continuation of an ended session (`continuesFrom`, new id), written once to the continuation's attention journal with `continues_from`                                                                                                          | ☐          |
| `session.hidden`                                                                                            | none                                       | the visibility decision (§ Session visibility)                                                                                                                                                                                                                        | ☐          |
| `executor.problem`                                                                                          | `executor`                                 | daemon self-checks: free space of volumes sessions use below `disk_low`; a daemon restart that orphaned sessions; the process that hosts a session's terminal gone (not a multiplexer probe: the daemon supervises that process)                                      | ☐          |
| `executor.unreachable`, `executor.recovered`                                                                | `unknown`                                  | the **hub**, when an executor's daemon channel is silent for `source_timeout` without a clean deregistration (a dead daemon cannot report its own death)                                                                                                              | ☐          |

Recognizers are fixture-tested per agent and version; they key on structure, not
on text that may be a suggested prompt, and a recognizer that cannot decide yields
no event rather than a wrong one. Kinds above marked ☐ are requested for classes 1
and 2 and registered only with their detector.

Control lines are not session events and ignore the selector, but **never the
visibility decision**: `feed.snapshot` begin/end, `attention.snapshot`, `feed.gap`
(events may have been lost; a snapshot follows), `source.degraded {server, since}`
and its retraction, and `reconcile` (the reader's model of its sessions is stale, § Resumption). A `feed.gap` is computed per reader and names no session: the
hub never forwards a per-session gap (for example an origin's outbox overflow) to a
reader that fails the visibility decision for that session, and to a reader that
passes it the gap says only that a snapshot follows. `source.degraded` names the
server, never a session. Whenever scope is narrowed instead of failing, the stream
says so with `scope.narrowed` (§ The command, Sandbox).

### Events

The channel spec's event ([§ Event shape](Agent-Notification-Channel.md#event-shape))
plus the fields a many-session reader needs. Additive: a single-session reader
ignores them; hook and drain-endpoint shapes are unchanged.

```json
{
  "cursor": "c1.8f3a2",
  "id": 41,
  "epoch": 1,
  "queue": "session:ses_01JD8A4CQ7M2X9V5N3T6H8KBWE",
  "late": false,
  "ts": "2026-11-04T11:03:22Z",
  "kind": "session.awaiting_input",
  "severity": "warning",
  "source": "executor:exec-a",
  "session": {
    "id": "ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE",
    "alias": "@worker-1",
    "executor": "exec-a",
    "server": "hub",
    "launched_by": "ses_01JD8A4CQ7M2X9V5N3T6H8KBWE"
  },
  "attention": {
    "state": "input",
    "reason": "menu",
    "question": {
      "id": "q7",
      "kind": "choice",
      "options": [
        { "id": "a1", "label": "Yes" },
        { "id": "a2", "label": "No" },
        { "id": "a3", "label": "Skip" }
      ]
    },
    "since": "2026-11-04T11:03:22Z",
    "actionable": true
  },
  "summary": "worker-1 is waiting on a menu with 3 options",
  "follow_up": "ah session show ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE",
  "trust": "substrate"
}
```

`launched_by` is present only if the reader may see that launcher session;
otherwise it is omitted (§ Session visibility).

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
- **Identity.** An event's key is `queue` + `epoch` + `id`, **assigned once, by the
  origin, at the moment the event is written**, and the same key rides on every path
  the event takes. `cursor` is opaque. A same-executor child's `session.finished` is
  written to its launcher's queue (today's recipient rule), is relayed to the feed
  under that same key, and so reaches a manager once, whether through the own-queue
  part or the fleet part of its monitor. When the recipient's queue lives on another
  executor, the origin cannot write into it (a queue lives in one executor's
  database), so the event is written to the **subject's attention journal** and
  relayed under that key; there is no second, parent-queue copy and so no second key.
- **Epoch.** Assigned by the server the session registers with (the local daemon for
  the local feed) at each registration. When a session re-registers (moves executor,
  restarts from scratch) the previous registrant's **unsent events** are still
  accepted for `source_timeout` x 10, so nothing is lost across the move; this is
  the one exception to the registrar-only rule (§ Architecture, step 3). Attention
  upserts carry `(epoch, version)` and the hub keeps the greatest by epoch, then
  version, so a late upsert from the previous registrant never overwrites the new
  registrant's level.
- **Dedup.** Per (queue, epoch) the daemon keeps, for each attached monitor and only
  for that process's lifetime (nothing is stored under a name), a delivered prefix and
  the delivered ids above it, and drops an event whose key it holds. It exists to
  merge the local feed and the hub feed without repeats; a restarted monitor starts
  empty and recovers by state or by `--since <cursor>`. A late event with a
  lower id than one already delivered is **delivered**. Ids this reader will never
  see (not selected, hidden, informational, dropped on overflow) would stall the
  prefix, so a `settled_through` watermark per (queue, epoch) advances it. Only the
  **origin** issues watermarks, and only for ids it has either had acknowledged by
  the hub or deliberately dropped (an overflow, which also relays a `feed.gap`); the
  hub never invents one from what it happened to receive, because an event still in
  an origin's outbox below a hub-computed watermark would be lost. The hub forwards
  the origin's watermark to each attached monitor **after** that monitor's filtering:
  ids withheld from it (selector, focus, visibility) count as settled for it. Folded ids are delivered, not settled. The set is bounded to 10 000 keys,
  past which the reader gets `feed.gap` and a snapshot rather than unbounded state.
- **Executor events.** `executor.*` events are about no session. Their schema is
  `{kind, executor, affects: {count, ids}, exec_seq}`; the key is `executor` + hub
  epoch + `exec_seq`, a sequence the hub (or, for `executor.problem`, the executor's
  daemon) assigns. They pass the visibility decision like any event: `affects` is
  computed **per reader** from the sessions that reader may see, and an executor
  event is delivered to a reader only when at least one of its visible sessions runs
  on that executor. A reader that can see none receives nothing about that executor,
  not even a count-free line, so neither an executor's name nor the number of
  sessions it hosts leaks.
- **Ordering.** Within a queue, `id`. Across queues and sources there is **no**
  order: lines appear in the order the reader's daemon received them. `ts` is the
  origin's clock, and a drained outbox event is `late: true`. Nothing infers
  causality from `ts`.
- **Cursor.** A line's `cursor` is compact and holds no daemon state (so no handle
  table exists to bound or persist). It has one entry per **feed** the monitor reads:
  the local feed and each server's feed. The hub numbers all its executors' events in
  one `seq`, so the entries are the connected servers plus one, at most 8; a monitor
  that would read a ninth feed refuses to attach (exit 1). It also carries one
  visibility marker: `c2.<feed>:<pos>[.<feed>:<pos>]...~<v>`, for example
  `c2.L:8f3a2.H:b71c0~4`. It uses only `[A-Za-z0-9._:~-]`, stays under 64 characters,
  and is printed on every line (`c=`) so a caller can resume from it and recognise a
  repeat.
  - **Server positions are opaque** (author proposal, D10): the hub encrypts and
    authenticates `(feed_id, seq, principal)` with a hub key. A plain global `seq`
    would give any reader the event rate of the whole hub, including events it cannot
    see (a volume side channel); an opaque position leaks nothing, and binding it to
    the principal means another principal's cursor is refused. The local feed's
    position is plain, since it carries only the local user's own sessions.
  - **`<v>` is the visibility-loss count.** When the visibility decision stops
    admitting a session to a principal (a rule change, incognito, a grown resource
    set), the hub appends an internal `visibility.lost` marker for that principal to
    the feed log. Markers are never delivered as lines, are retained with the log
    (they are an index over it, FMON-AREQ15), and `<v>` is their count up to the line.
    § Resumption uses it to reconcile after a restart.
  - An unknown or foreign feed, an entry that does not decrypt, or a position before
    what the retained stores hold yields `feed.gap` and a snapshot, never a silent
    skip.
- Retraction and supersession are the channel spec's; the line format marks them.

### Focus

One command, one combined stream by default; `--focus` narrows it, so an
integration that wants only some things still runs a single command and several
differently-focused monitors can run when a harness prefers them.

| Focus       | Delivers                                                                                                                                    |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `attention` | events that enter or change an actionable state, their retractions, and `session.resumed` / `session.continued` (the session is live again) |
| `executor`  | `executor.*` events                                                                                                                         |
| `journal`   | Manager Journal entries and context deltas ([Manager-Agent.md](Manager-Agent.md) FM-AREQ23; `--scope` narrows within it)                    |
| `info`      | the non-actionable remainder (`session.slow`, `issue.confirmed`, `session.completed`, …)                                                    |

The default is `attention,executor,journal`; `--focus` replaces the default list
(`--focus attention,executor,journal,info` is everything). Control lines are
delivered under every focus. The Manager's canonical monitor is therefore a
filter on this command, merged into the same stream, not a second command.
Whether the workspace feed ([Workspace-Feed.md](Workspace-Feed.md)) joins as
another focus is D8.

**The own-queue part.** Without `--focus` the own-queue part is delivered unfiltered,
exactly as today's stream (so `session.slow` and the like still arrive there). With
`--focus` the own-queue events are filtered by the same groups: an event passes if its
kind belongs to a selected group (`session.slow` and the other non-actionable kinds are
`info`). One rule, stated once: `--focus` applies to both parts.

**Journal entries** are not session events and have their own visibility rule: an
entry is delivered to a reader only if the reader may see the journal's owning
session (the Manager; its resource set is checked as for any session), and an entry
that names a session the reader may not see is withheld. Entries are never delivered
to every monitor by default.

Serves: FMON-AREQ13.

### Cost control

The aim is the fewest tokens the agent must read (FMON-AREQ8).

By default a fleet-scope stream delivers events that enter or change an actionable
state, their retractions, and control lines; the own-queue part of the default
stream is unfiltered as today (§ Focus).

Folding is **presentation only**: it never changes which keys count as delivered.
It is computed **per reader, after the visibility filter**, so a fold never counts
or names a session the reader may not see. Buffering model: an event of a foldable
kind (one that needs no reply, rule 3) is held for at most `fold_window` (2 s). At
the end of the window, if at least `burst_fold` events of one kind and cause are
held they print as one fold line; otherwise each prints on its own line then. Events
that need a reply are never held.

1. **Per session.** Events of one session within the fold window (2 s) fold into
   the last one _of the same kind_; a different kind is never folded away.
2. **Across sessions.** When at least `burst_fold` (default 5) events of the **same
   kind and the same cause** arrive within the fold window, they are presented as
   one line listing the session ids:
   `AH fold <ts> <severity> <kind>/<cause> n=<N> sessions=<ids> [+K] c=<cursor> -> <follow_up>`,
   for example
   `AH fold 2026-11-04T11:03:24Z warning provider/usage_limit n=12 sessions=ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE,ses_01JD8Z4CR1F7A2B9C4D6E8GHJK,ses_01JD8Z4CS5K3M7P9Q2R4T6VWXY,+9 resumes_at=14:30 c=c1.8f3b1 -> ah session list --actionable --launched-by @main`.
   The cause is the part of the event that makes the fix the same: the `reason`
   and, where it applies, `resumes_at`, the executor, or the `outcome`. Ids are never
   truncated individually: the list stops at the line cap and the rest are counted
   as `+K`. The `follow_up` is the reader's own actionable listing, which shows each
   session's state and reason and so includes the ones the line did not name. The
   folded keys count as delivered and their state stays in the snapshot.
3. **Never folded.** Events of different kinds; and every session that needs a
   reply: `input` states, any state carrying a `question`, and `idle` items keep
   their own line, so a question is never hidden inside a count.
4. **Executors and sources.** A casualty of an open `executor.problem` or
   `executor.unreachable` folds into that executor's line (with `affects`). A
   `source.degraded` subsumes the `unknown` transitions it causes into that one
   line (with a count), and recovery is one line too, so a hub outage never wakes
   the reader once per session.
5. **Late members.** An event of a fold's kind and cause arriving after the fold
   line was written prints as its own line.
6. **A session that stops being visible.** Lines are immutable: an earlier fold line
   that named the session is not rewritten. The reader gets the session's
   `session.hidden` line, which names only the session id and carries no reason
   (§ Session visibility), and the session is removed from later folds and snapshots.

Serves: FMON-AREQ8.

### Snapshot

`feed.snapshot` begin, one `attention.snapshot` line per selected actionable
session, `feed.snapshot` end. It is the level the edges lead to and replaces
history on first attach, after a gap, and for a session joining the selection. It
is computed from per-session attention, which the relay carries as a level-triggered
upsert, so it is correct even when the events behind it are gone.
A monitor prints it on attach unless told otherwise (§ Resumption);
`--snapshot` prints it and exits (its purpose, below). In the line format it is
collapsed to one `AH-CTL … snapshot` line giving the count per state, the cursor the
stream would continue from, and the `follow_up`
`ah session list --actionable <selector>`, so a restart does not wake the reader once
per session; the same folding rule (§ Cost control) applies to sessions that share a
state and cause. Sessions that need a reply (those with a `question`) are listed
individually in it, with their ids and their question and option ids (labels only for
readers who hold Drive, § Attention), so they can be answered without a second
command.

**Endings the set leaves out.** Non-actionable endings (`done`, `killed`) are not in
the set, so a monitor that attaches without a cursor would never learn that a worker
it was waiting for finished while it was away. The attach output therefore adds one
line counting the endings per outcome in the view-clearing window
(`view_clear_after`, § After a session ends):
`AH ended <ts> done=3 killed=1 [ids=<ids>, only when at most 5] -> ah session list --status ended --launched-by @main`.
It states a count, not a history, and covers only sessions the reader may see. With
`--since <cursor>` the line covers the endings since the cursor instead and adds
`cleared=<N>` for abnormal endings the view-clearing delay cleared in between. **What
is lost without a cursor:** an ending older than the window, and the identity of
endings beyond the count. A caller that must not miss an ending keeps the cursor
(§ Resumption).

Serves: FMON-AREQ5, FMON-AREQ8.

### Architecture and data flow

```text
 executor A                       hub (star centre)            reader's executor
 ┌───────────────────────┐        ┌──────────────────────┐     ┌──────────────────────────┐
 │ session queues (truth)│        │ feed: seq, feed_id   │     │ local daemon             │
 │ detectors ─▶ attention│─relay─▶│ attention per session│─SSE▶│  merge(local feed,       │─▶ ah agent
 │ outbox (durable)      │◀─acks──│ visibility decision  │     │   hub feed minus own)    │   monitor
 └───────────────────────┘        │ executor.unreachable │     │  + per-monitor dedup (memory) │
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
   the oldest non-actionable rows, relays a `feed.gap` for the session (which the
   hub forwards only to readers that pass the visibility decision for it) and
   advances its watermark past the dropped ids. On a clean shutdown the daemon
   deregisters. The topology is the federated-hub star: executors and readers never
   connect to one another, only to the hub, and information flows both ways on those
   connections (events up, feed and commands down).

   **Relation to the existing daemon channel.** Auto-Daemonization item 6 already
   keeps `GET /api/v1/daemon-channel` open as a reverse stream on which the server
   sends the daemon requests for its sessions (attach, diff, logs, files).
   The relay is the opposite direction on the same connection (events and attention
   upserts up, with the outbox and acknowledgements); the daemon-verified key send
   (§ Acting on events) is one more request type on the daemon channel. No second
   connection is opened.

   **Registration metadata.** For the visibility decision the hub needs, per
   session and kept current by upserts: the launcher session id, the executor, the
   `incognito` flag, the launching user, and the resource set (repository ids and
   data-source names, never paths or contents). Auto-Daemonization item 6 says a
   server learns only the agent, machine name, description, times, status and
   events, "never its working directory or prompt"; sending resource ids and the
   launcher id widens that list, which the operator's decision that everything goes
   to the hub permits and which is a pending amendment to that item (§ Dependencies).
   Summaries are produced by the substrate from fixed templates; a
   `trust: external` summary is relayed because the hub holds everything, and is
   marked wherever it is shown.

3. **Hub feed.** The hub appends each event (assigning `seq`) and keeps the latest
   attention per session. It **accepts events and attention for a session only from
   the daemon that registered it** and rejects a mismatch, so one daemon cannot
   preempt by dedup or forge another's session; the one exception is the previous
   registrant's unsent events during an epoch handover (§ Events, Epoch), and its
   attention upserts lose to the new registrant by `(epoch, version)`. It serves `GET /api/v1/feed/events`
   (SSE, `Last-Event-ID`/`since`, selector and focus as query parameters) and `GET
/api/v1/feed/attention`. Every delivery passes the session visibility decision
   (below), never trusting the event. `ah session list` reads the same attention.
   The hub owns `executor.unreachable`.
4. **Merge.** The reader's local daemon serves the same endpoints for its own
   sessions and, in Connected Servers Mode, subscribes to each server's feed with
   the hub's events for its own origin excluded, so each session has exactly one
   source. **The local part obeys the same visibility decision**: the local daemon
   evaluates it with the last rule set and session metadata it received from the hub
   (cached, so a revocation reaches the local part as soon as the daemon is
   connected, and a daemon that has never connected has no rules to apply). With no
   hub configured (a single-user setup) the local daemon serves the local user's own
   sessions to that user, the only reader there is; `--local` never contacts a
   server and applies the cached rules. It keeps one position per source and the
   dedup state for each attached monitor in memory only, and stores nothing under a
   name; the position is what each printed line's cursor carries, so a caller resumes
   from the last line it read (at-least-once: a crash between a line being written and
   the caller reading it repeats that line, and the key makes the repeat
   recognizable).
5. **Reader.** `ah agent monitor` talks to its local daemon, auto-spawned as for
   every `ah session` command. **Sandboxed readers:** a sandbox hides the daemon
   database and serves a monitor only its own session (channel spec § The command).
   A fleet scope therefore needs a daemon route authorized by the session's
   capability token ([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) § Daemon
   authentication) and limited to sessions the caller launched; this spec requires
   it (§ Dependencies). Where it is absent the command **never narrows silently**: it
   keeps streaming the own queue and says so in-band with an
   `AH-CTL … scope.narrowed` line naming what is missing (once per start); an
   explicit selector additionally fails with exit 1.

**Resumption.** The author's response to the operator's question why monitors need
reader slots (D4): they do not. Monitors are independent and coexist, including
several under one session; each receives every event matching its scope, and the
daemon stores no reader name and no reader position. There are two ways to resume,
which the operator confirmed for the first:

- **`--since <cursor>`** continues exactly after the line that carried the cursor
  (every line carries one, `c=`). A cursor from another feed, or pointing before what
  the retained stores below still hold, yields `feed.gap` and the actionable set,
  never a silent skip. A bare integer stays an own-queue event id. **Replay is
  evaluated against the rules in force now**, never the rules of the time of the
  event: an event the reader could not see today is not replayed, and history from
  before the reader was granted a session is withheld (nothing is retroactively
  granted). **Visibility lost in between.** If the principal's visibility-loss count
  has moved past the cursor's `~<v>` (§ Events, Cursor), a session the reader held may
  be gone, and the monitor has no memory of what it showed before the restart. It
  prints `AH-CTL <ts> reconcile visibility changed since the cursor; discard the
sessions you hold and rebuild from the set below` and then the snapshot. It names no
  session, since naming one would confirm to the reader that a session it can no
  longer see exists. The reason-free `session.hidden` line is therefore produced only
  by a running monitor, for a session that monitor itself showed.
- **Recovery by state.** Without a cursor, a monitor prints on attach the currently
  actionable set (the snapshot, one folded line per state with its cursor), then
  streams events after that cursor. A restart therefore loses nothing that still
  needs action, and an event that has already stopped needing action is not
  replayed. `--since now` skips the set; `--since start` replays what the retained
  stores hold. Printing the set at every attach is the operator's decision (2026-11-04), as are stateless coexisting monitors.

`--until-event` is the same rule in blocking form: without `--since` it prints the
actionable set at once if there is one, else blocks for the next event; with
`--since <cursor>` it prints the next event after it. It stores nothing, so an agent
that died before reading an event simply re-runs it and gets the set (or the same
cursor continuation). **The re-arm form is `--until-event --since <cursor of the last
line read>`.** A re-arm without a cursor is correct but is paid for: while anything
stays actionable (a crashed worker waiting for `complete`), every run returns at once
with the same set, and a harness that wakes its agent on exit wakes it once per run.
The first run therefore prints its continue-from cursor on the set line (the
`AH-CTL … snapshot` line carries `c=`), so the agent always has one to pass. A
non-actionable ending is reported once as an event and appears in the attach output
only as the count of § Snapshot; an agent that waits for "all workers done" re-arms
with the cursor, or reads that count.

**No retention of its own.** The monitor keeps no store of results. The stream is
derived from data Agent Harbor retains anyway: the per-session queues (at the
origin, and as the session's history on the hub), the AHR session recordings and the
Manager journals. The hub's `seq` indexes events in that history; it has no expiry
setting of its own, and an event lives as long as its session's retained history
does. The only state specific to monitoring is the in-memory dedup state of each
attached monitor, which is bounded (§ Events, Dedup). Nothing in this spec promises replay
beyond what those stores keep; when they have less, the reader gets a gap notice
and a snapshot.

**Failure behaviour.**

| Failure                                                                   | Reader sees                                                                                                                                                                |
| ------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Hub unreachable from the reader's daemon                                  | `source.degraded` once; local sessions keep flowing; hub-sourced sessions become `unknown` after `source_timeout`; on return, retraction and a resume from its cursor      |
| Hub unreachable from executor A                                           | after `source_timeout` the hub raises `executor.unreachable` for A's sessions; on reconnect the outbox drains (`late`) and `executor.recovered` follows                    |
| Executor A down, daemon killed                                            | `executor.unreachable`; sessions `unknown`                                                                                                                                 |
| Executor A shut down cleanly                                              | deregistration: its sessions are `ended` or `unknown/deregistered` without an alarm                                                                                        |
| Hub database replaced                                                     | new `feed_id`: `feed.gap`, snapshot                                                                                                                                        |
| Local daemon down and cannot start                                        | exit 75 with a stderr message; a harness that supervises the process sees the exit                                                                                         |
| Monitor killed and restarted                                              | without a cursor, the actionable set and the `AH ended` count on attach, then live events; with `--since <cursor>`, exact continuation; repeats are recognizable by cursor |
| Monitor restarted with `--since <cursor>` after the reader lost a session | the cursor's `~<v>` is older than the principal's loss count: `AH-CTL reconcile`, then the snapshot; no session is named                                                   |
| Session not registered with any hub                                       | visible only on its own executor's local feed (§ Dependencies)                                                                                                             |

No step reads a multiplexer. Recognizers read the recorded PTY stream and proxy
traffic the daemon already holds.

Serves: FMON-AREQ4, FMON-AREQ7, FMON-AREQ11, FMON-AREQ15.

### Session visibility

Whether a reader may see a session is **one decision point**, the _session
visibility decision_, evaluated at the hub:

```text
visible(principal, reader_session, session) -> visible | hidden
```

`principal` is the authenticated user the reader acts as; `reader_session` is the
session the reader runs in, if any (a monitor run inside a session), and is what the
launcher exception is evaluated on.

- The **session resource set** is `HistoryExposedRepos(S)` (the repositories whose
  code or files the session has been exposed to,
  [Credentials-Management.md](Credentials-Management.md)) together with the
  sensitive resources in the session's `data-sources` grant
  ([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md)).
- **Reader identity (author proposal, D1).** The decision's first argument is the
  authenticated principal of the reader: for a person at a terminal, the user; for a
  **session-bound monitor** (the bootstrapped one, or any `ah agent monitor` run
  inside a session) the principal the session runs as, which is the launching user
  carrying the session's capability token, **together with its own session id**. A
  session never gains rule grants of its own; it presents its launching user's. The
  user-level launcher exception does not carry over to a session-bound monitor: it is
  evaluated on that session's launcher chain only (below), so a sandboxed worker that
  shares its user's principal does not see what the user's other managers launched.
- **Rule 1 (operator).** A reader sees a session only when it can access **all** of
  the session's resources, as the access model below defines it (team gate,
  `session.observe` for every project, `data_sources` scope).
- **Rule 2 (operator).** A session whose resource set is empty is visible to every
  reader that can reach the workspace under the existing org and team membership
  ([Organizations-and-Teams.md](Organizations-and-Teams.md)), unless it is
  **incognito**; an incognito session is visible only to its **incognito audience**
  (Vocabulary). Rule 2 replaces only the resource checks (steps 2 and 3 of the access
  model); it does **not** bypass the team gate (step 1): a non-member of the session's
  team does not see it, and a resource-less personal session (no team) is visible to
  its own user and to no other. A session that later becomes resource-bearing is
  governed by Rule 1 from then on.
- **Incognito composes with Rule 1 (author proposal, D1).** Incognito narrows the
  audience, it never widens it: visibility is "in the incognito audience **and**
  Rule 1", except for the launcher exception below.
  A driver who is not granted the session's resources therefore does not see an
  incognito resource-bearing session.
- **Launcher exception (operator requirement, FMON-AREQ18).** A reader always sees the sessions it
  launched, directly or transitively, whatever their resource set: it created them
  and may already drive them, so Rule 1 cannot hide a worker from the manager that
  started it, and a zero-setup manager need not be granted every resource its
  workers touch. Incognito never hides a session from its launcher chain. Anyone
  else follows Rules 1 and 2.
- **Where it runs:** at the hub, **per event** and per snapshot delivered to a reader,
  so a reader never receives what it could not have read at the source. The
  selector, the snapshot, `attention` in `ah session list`, `follow_up`, `launched_by`,
  executor events, folds, gap notices, journal entries and the feed endpoints all call
  the one decision, and the local daemon applies it to the local feed (§ Architecture,
  step 4). A field that would name a session the reader may not see is omitted:
  `launched_by` is dropped when the launcher is hidden from that reader. The
  alternative, evaluation at the origin, is stricter but harder to keep consistent
  (D1).

**The access model.** The decision reuses the existing team and organization
authority model and adds to it; it does not introduce a parallel rule table. The
model was read in [Organizations-and-Teams.md](Organizations-and-Teams.md)
(§ Membership and Access: team roles `team_admin | member | viewer`; access to a
team-owned resource needs team membership **in addition to** the org-context grant
and share/RBAC, and team membership never widens org authority),
[Organizational-Context.md](Organizational-Context.md) (§ `org` configuration schema
and § Request categories: grants on `[[org.roles]]`, scoped by `projects = [...]`,
people in `[[org.people]]`; the effective permission is the intersection of the
session's consent boundary and the person's role grants) and
[Session-Sharing.md](Session-Sharing.md) (§ Access Control, Baseline: Drive needs
`task.steer` for the session's project, and an under-granted caller is capped at
Suggest). The operator approved this design (2026-11-04, FMON-AREQ21): a reader may see a session when all three hold:

1. **Team gate.** The reader is a member of the session's team at `viewer` or above
   (`team_members`, resolved at the `grantee_resolver` seam). A session with no team
   (a personal workspace) passes this gate for its own user.
2. **Observation grant.** The reader's org role holds the request category
   **`session.observe`** (new) for **every project** the session touches. The
   session's projects come from its repositories (`HistoryExposedRepos(S)`), mapped to
   projects by the existing `projects = [...]` scope of the role; no new scope key is
   needed for repositories. An existing category does not fit: `task.steer` is the
   authority to act on a session (Drive, and mint), so reusing it would let every
   viewer who may observe also steer, and it would deny a reviewer who may watch but
   not steer; `task.create` and `feedback.answer` are narrower acts again. Observation
   is a distinct, weaker grant.
3. **Sensitive-source scope.** For each sensitive resource in the session's
   `data-sources` grant, the reader's role names it in a parallel scope key
   **`data_sources = [...]`** (new, operator-approved name) on the same role, with a
   glob over the **full source name**, the name that follows `data-sources.` in
   [Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) (`directory:finance`,
   `llm-chat-history:gemini:alice@corp.example`). A pattern is literal except `*`,
   which matches any run of characters **including colons**, and matches the whole
   name. Names are structured as `<kind>:<rest>`, so a grant for a whole kind is
   written `kind:*` and `*` alone grants every source; matching across colons keeps
   that one token. The matching of `projects` is that of
   [Organizational-Context.md](Organizational-Context.md) and is unchanged. A role
   with no `data_sources` key sees no session that touches a data source.

"All of its resources" is therefore evaluated per resource with the roles' existing
scoping: a session is visible only if no repository or data source it touches falls
outside the reader's grants. Incognito and the launcher exception (below) apply on
top. The intersection rule holds: a role's `session.observe` is bounded by the
org-context authority, and team membership only gates which team's sessions are
reachable.

```toml
[[org.roles]]
id = "reviewer"
grants = ["session.observe"]
projects = ["reprobuild", "reproos"]     # existing scope key, for repositories
data_sources = ["team-mail"]             # new scope key, for sensitive data sources
```

- A missing grant means deny: a resource no role grants the reader hides every
  session that touches it.
- **No access rules configured (author proposal, D2).** A hub whose organization
  configuration carries no `session.observe` grant and no `data_sources` key on any
  role admits every member of the session's team as an observer: the team gate
  (step 1) alone decides, so a single-team OSS hub works with no setup. The first role
  that carries `session.observe` or `data_sources` puts the rules in force, from which
  point a missing grant denies. `ah health` reports "no access rules configured:
  every team member sees every session of the team" while the permissive default
  applies.
- **Invisible is not denied.** Any command that names a session the caller may not
  see (`show`, `prompt`, `complete`, `attach`, `logs`, …) answers "no such session"
  with the status of an unknown id (exit 1), exactly as for an id that does not
  exist. "Denied" (exit 3 where the command defines it) is reported only for a
  session the caller can see and lacks the privilege for, so a refusal never
  confirms that a hidden session exists.
- **OSS hub.** The rules are the administrator's organization configuration (the same
  `[[org.roles]]` and `[[org.people]]`, layered and pinnable like the rest of
  [Configuration.md](Configuration.md#organization-people-and-grants-as-configuration));
  team membership comes from `team_members`. The hub evaluates the decision per
  event from these, and re-reads them when configuration changes; a reader that loses
  access to a resource of a running session gets the `session.hidden` line below.

**Forge-derived rules** (deriving the same rule set from what a VCS forge grants each
person on each repository) are supplied by the platform repository, if at all, as a
source of the same rule set or as another implementation of the decision point. They
are not specified here.

**Edge cases** (author proposals, D1):

- A session **turning incognito mid-run** is hidden from everyone outside its
  incognito audience (Vocabulary; drivers must also satisfy Rule 1), by the
  same `session.hidden` line.
- A session **becoming resource-bearing** (it reads a restricted source, so its set
  grows) is governed by Rule 1: a reader whose rules do not grant every resource
  now loses it.
- When a reader that could see a session no longer can, it gets one `session.hidden`
  line carrying only the session id and **no reason** (a reader cannot tell whether
  the session went incognito, grew a resource, or the rules changed), the session
  leaves its snapshots and later folds, and later events are not sent. A reader that
  never saw the session gets nothing. The line is produced by a running monitor for
  a session it showed; after a restart the reconcile rule of § Resumption applies
  instead. When the reader can see it again, the session
  re-enters through an `attention.snapshot` line.

**The incognito flag** (a pending amendment to [CLI/session.md](CLI/session.md)
launch flags and the REST launch fields). No session visibility flag exists today.
The spelling is the operator's decision (2026-11-04): the session launch flag is
`--incognito` on `ah session new` and the launchers sharing its options, recorded on
the session. The only earlier use of the word, `ah ask --incognito` (an ephemeral
provider conversation, [Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md)),
is **renamed `ah ask --private`**, so the two never clash; the old spelling is
retired. The code ships the old spelling (`AskArgs` in `crates/ah-cli/src/ask.rs`,
with `--no-incognito` and `resolve_incognito_with_env`), so the rename is a pending
code change that this spec does not make; none of the specs promises compatibility
for it, so no deprecated alias is specified.

Serves: FMON-AREQ12, FMON-AREQ16.

### The command

```text
ah agent monitor [SELECTOR] [--session <ID>...] [--local | --server <NAME|URL>]
                 [--focus <FOCUS>...]
                 [--since <CURSOR|start|now>] [--snapshot | --until-event]
                 [--format line|json | --json] [--database <PATH>]
```

| Flag                           | Purpose                                                                                                                                                                                                                                                                                                                                                                         |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| selector flags                 | § The selector flags                                                                                                                                                                                                                                                                                                                                                            |
| `--session <ID>` (repeatable)  | Exactly these sessions (id, prefix, `@alias`). One id and nothing else is today's command: its `--since <event-id>` and exit-at-end                                                                                                                                                                                                                                             |
| `--local`                      | This executor's sessions only, never contacting a server                                                                                                                                                                                                                                                                                                                        |
| `--server <NAME\|URL>`         | One server's feed, resolved as for `ah session --server`; default: the federated view                                                                                                                                                                                                                                                                                           |
| `--focus <FOCUS>`              | Narrow the combined stream to these groups (§ Focus); comma-separated or repeated                                                                                                                                                                                                                                                                                               |
| `--since <CURSOR\|start\|now>` | Resume from a cursor a line carried (and, with `--until-event`, acknowledge it). A bare integer is an **own-queue event id** (so existing re-arm instructions keep working) and is refused with a selector or several `--session`. Extends the id-only `--since` of `ah inbox watch`                                                                                            |
| `--snapshot`                   | The actionable set in the stream's own line format, **plus** executor-level alarms, with the cursor to continue from. Stateless: it reads and writes no reader position and is idempotent. This is what `ah session list --actionable` cannot give: a cursor consistent with the stream, so a scheduled agent can follow it with `--until-event --since <cursor>` without a gap |
| `--until-event`                | Print the next event or batch, exit 0: the blocking form for a background command whose exit wakes its caller. It stores nothing; re-arm with `--since <cursor of the last line read>` (§ Resumption)                                                                                                                                                                           |
| `--format line\|json`          | `line` (default; § Line format) or `json`, one object per line                                                                                                                                                                                                                                                                                                                  |
| `--json`                       | Alias of `--format json`, so the flag reads as in `ah session` and `ah inbox`                                                                                                                                                                                                                                                                                                   |
| `--database <PATH>`            | As today; single `--session` on this executor only. Refused with a fleet scope **except** the lone own-session form below                                                                                                                                                                                                                                                       |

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
continuously, also while it has launched nothing, but **lazily**: while the set of
sessions it launched is empty it holds no feed subscription, only a local check
that wakes when its daemon records a launch by this session, so a leaf worker's
monitor costs what today's does. This is the one case where `--database` is
accepted beside a fleet scope: it only locates the own queue. A session that launched nothing sees today's own
stream (in the new default framing, below). The default scope ends when the own
session ends, as today.

**What the channel keeps.** "Stateless" is the monitor's own property: it stores no
position under a name. The own-queue part still honours the positions the _channel_
stores, which are the channel's and not the monitor's: `proxy-inject` and
`tui-inject` (what the Active Proxy note and TUI injection already delivered into the
agent), `monitor-delivered` and the hook's `hook:<session>`. A second monitor over
the own queue therefore does not re-deliver an event the note already put in front of
the same agent, with or without `--since` (channel spec § The command). That is the
one case where a monitor does not receive "every matching event", and it is
deliberate: the agent has already seen that event. The fleet part has no such rule
and delivers everything that matches.

The active proxy that injects the bootstrap controls the parameters it passes, so
the full automation may use explicit or non-standard parameters; the default
exists for agents that were told to drive Agent Harbor after reading its skill
files.

**Sandbox.** Where the capability-token route is absent, the _default_ scope falls
back to exactly today's own-queue stream but **says so in-band**, once per start:
`AH-CTL <ts> scope.narrowed fleet part unavailable: no daemon route for this sandbox; own queue only`
(and the same line on `--json` as a control object). A manager that believes it is
monitored its fleet is therefore never left unaware. An _explicit_ selector fails
with exit 1, naming the missing route (§ exit status). Until the route ships, a sandboxed manager
gets no fleet part, so the first slice includes the route or accepts that the
sandboxed common case reports `scope.narrowed` (§ Implementation gap).

An explicit-selector stream otherwise never ends. `--until-event` with nothing
actionable blocks until there is an event; it never exits immediately. `--snapshot`
with nothing actionable prints nothing and exits 0.

**Exit status** (the numbers are author proposals the operator accepted as "any
sound choice is fine"). The shape follows the CLI specs that define a table, such as
[CLI/account-limits.md](CLI/account-limits.md) § Exit status (0 success, 1 error, 2
usage, then specific codes from 3), over the general `0` success / non-zero otherwise
of [CLI/README.md](CLI/README.md) § General Exit Codes.

| Status | `ah agent monitor`                                                                                                                                                                              | `ah session prompt --answer`                                                                                                                                                                                                       | `ah session complete`                                                                                                                                                |
| ------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0      | `--snapshot` or `--until-event` printed; a stream ended because its scope ended (the single `--session`, or the own session in the default scope)                                               | the answer is in place: the keys were sent and landed, or `already_answered` (nothing sent)                                                                                                                                        | every named session was marked complete                                                                                                                              |
| 1      | An error: an unreadable database, a daemon refusal not listed below, a `--session` the caller may not see ("no such session"), the sandbox route missing for an explicit selector, a ninth feed | An error: no such session (including one the caller may not see), the daemon could not be reached                                                                                                                                  | As `--answer`, for any named id that is unknown or invisible                                                                                                         |
| 2      | Usage: no scope outside a session, `--database` with a fleet scope, a bare integer `--since` with a selector                                                                                    | Usage: no `--answer`; `--text` given for an option that takes none, containing a control character, or longer than `answer_text_max`                                                                                               | Usage: no `SESSION_ID`                                                                                                                                               |
| 3      | (not used)                                                                                                                                                                                      | Refused, nothing further sent: the prompt changed (`stale_question`, `no_question`, `unsettled`, `no_such_option`, `not_landed`; the current prompt is printed), or `denied` (the caller lacks Drive or the consent-boundary flag) | Refused, nothing changed: the session has not ended, its ending is only `lost` (unconfirmed), or `denied` (the caller lacks `session.complete` or the boundary flag) |
| 75     | The stream cannot be maintained (the local daemon cannot be reached or started): restart it                                                                                                     | (not used)                                                                                                                                                                                                                         | (not used)                                                                                                                                                           |

**Choices behind the table.** A missing sandbox route is neither a usage error (the
flags are right) nor transient (re-running the same command in the same sandbox
cannot succeed), so it is exit 1, not 2 or 75. A cursor that cannot be resumed is not
an error at all: the same stream prints `feed.gap` and the snapshot (§ Resumption),
so exit 75 is kept for a stream that cannot be maintained. `already_answered`
succeeds without sending keys, which is why exit 0 for `--answer` means "the answer
is in place", not "keys were sent". `ah session complete` takes several ids and
handles them independently, in order; it exits 0 only if every id was marked,
otherwise with the highest-ranked failure (1 over 3), with one stderr line per failed
id, and the ids already marked stay marked (the mark is per session and reversible).
"No such session" and "a session the caller may not see" are one answer (§ Session
visibility).

`75` is `EX_TEMPFAIL` of BSD `sysexits.h`
(<https://man.freebsd.org/cgi/man.cgi?query=sysexits>): a temporary failure the
caller should retry. No existing Agent Harbor spec uses it or cites `sysexits.h`; it
is chosen because it is the upstream convention for exactly that meaning, and a
supervisor can tell "restart me" from an error. **Compatibility:** today's
`ah agent monitor` (`crates/ah-cli/src/agent/monitor.rs`) returns an `anyhow` error
on a failed read or a refusal, which the CLI maps to status 1, and exits 0 when the
session ends; a supervisor that restarts on any non-zero status keeps working, and
one that distinguishes 1 from 75 can now tell a transient loss from a fault. `3`
for a refused menu answer does not clash with `CLI/session.md`, which defines no
exit-status table for `ah session prompt` (the existing failed-prompt case exits
non-zero without a number).

**Monitors coexist.** There are no reader names. Any number of monitors may run
over one scope, including inside one session, and each independently receives every
event matching its scope (the operator's question: what is the issue with everyone
getting the events they request?). A hand-started `ah agent monitor` beside the
proxy-bootstrapped one is not a conflict and nothing exits, takes over or
flaps. The caller's cost is the duplicate lines (§ One-liners). Because the
bootstrapped monitor already covers a session in Agent Harbor, the agent has nothing
to start by hand there.

**Presence and delivery records for the proxy** (open decision, D4). The proxy's
first-response bootstrap needs to know whether **at least one** live monitor covers
the session, and the Active Proxy note needs to know which events a monitor has
already put in front of the agent. The channel spec records one heartbeat row per
queue, reader `monitor`
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § `ah agent monitor`:
a heartbeat every 5 seconds, withdrawn when the stream ends, stale after 30
seconds), **and** one delivery row, `monitor-delivered` (`MONITOR_DELIVERED_READER`
and `MonitorPresence::record_delivery_above` in
`crates/ah-notification-routing/src/agent_session_presence.rs`), which every monitor
advances with `MAX` before it writes and which the note's claim
(`claim_unless_monitor_attached` in
`crates/ah-notification-routing/src/agent_event_queue.rs`) reads as "already
delivered". Both rows are shared by every own monitor of the queue, so with two
monitors one monitor's exit would withdraw the other's presence (the proxy would
bootstrap a third), and a monitor whose output reaches nobody (`--since now`, stdout
discarded) would advance the shared delivery position and make the note skip events
that no live monitor delivered. Required channel change (pending amendment): **both
rows are per monitor instance** (a random instance id in the key, `monitor:<instance>`
and `monitor-delivered:<instance>`). Each monitor heartbeats, advances and withdraws
only its own rows; "a monitor is attached" means any presence row is fresh; and the
note skips events at or below the **minimum** of the delivery positions of the live
instances (a stale instance's row is ignored). The minimum can cost an occasional
duplicate (the note delivers what the laggard has not delivered); it can never lose
an event. The monitor's own read of the note's `proxy-inject` position is read-only
and unchanged, and the hook's `hook:<session>` reader keeps its own stored position as
today (it is the notification hook, not a monitor).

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
AH <ts> <severity> <state>/<reason> <session-id> <alias|-> <executor> c=<cursor> [resumes_at=<time>] [count=<N>] [inbox=<waiting|drafted>@<answer_at>] [q=<question_id> opt=<option_id>:"<label>"... | q=<question_id> kind=<kind> opts=<N>]: <summary> -> <follow_up>
AH <ts> <severity> <kind> <session-id> <alias|-> <executor> c=<cursor>: <summary> -> <follow_up>
AH fold <ts> <severity> <kind>/<cause> n=<N> sessions=<ids> [+K] c=<cursor> -> <follow_up>
AH ended <ts> <outcome>=<N>... [ids=<ids>] [cleared=<N>] -> <follow_up>
AH-CTL <ts> <kind> <detail>
```

The first form is for an event with an attention state; the second for one
without (own-queue events such as `session.slow`). Every event line carries `c=`,
its cursor, so a caller can resume from it (`--since <cursor>`) and recognise a
repeat; a line with a question carries `q=`, its question id, and `opt=`, the
offered options as `id:"label"` pairs, so the agent answers with
`ah session prompt <id> --answer <option id>`. Labels come from the agent's screen
and are therefore external: each is reduced to the characters `[A-Za-z0-9 ._:/-]`
(any other character becomes `?`), cut to 40 characters and printed in double
quotes, so a space cannot split an option and text such as `a9:` inside a label
cannot pose as an option id. The option list as a whole carries the `[external]`
marker. Ids are never cut. A reader without Drive gets `q=<id> kind=<kind> opts=<N>`
and no `opt=` (§ Attention). The answering command takes the id, never the label.
The fifth shape, `AH ended`, is the attach count of § Snapshot.

```text
AH 2026-11-04T11:03:22Z warning input/menu ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE @worker-1 exec-a c=c2.L:8f3a2.H:b71c0~4 q=q7 opt=a1:"Yes" a2:"No" a3:"Skip" [external]: waiting on a menu with 3 options -> ah session show ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE
AH~ 2026-11-04T11:04:10Z info input/menu ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE @worker-1 exec-a c=c2.L:8f3c0.H:b71c1~4 of=c2.L:8f3a2.H:b71c0~4: the menu was answered -> ah session show ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE
AH-CTL 2026-11-04T11:09:00Z source.degraded hub unreachable since 11:08:30Z; local sessions only
AH 2026-11-04T11:05:40Z warning provider/usage_limit ses_01JD8Z4CR1F7A2B9C4D6E8GHJK @worker-2 exec-b c=c2.L:8f3b0.H:b71d4~4 resumes_at=14:30 q=q9 opt=a5:"Wait for reset" a6:"Switch account" [external]: worker-2 hit a usage limit -> ah session show ses_01JD8Z4CR1F7A2B9C4D6E8GHJK
AH 2026-11-04T11:06:10Z warning idle/no_report ses_01JD8Z4CS5K3M7P9Q2R4T6VWXY @worker-3 exec-a c=c2.L:8f3b4.H:b71d9~4 inbox=drafted@11:16: worker-3 ended its turn and a draft answer is ready -> ah session report ses_01JD8Z4CS5K3M7P9Q2R4T6VWXY
AH 2026-11-04T11:06:30Z warning degraded/children_lost ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE @worker-1 exec-a c=c2.L:8f3b8.H:b71e0~4 count=2: two background runs died -> ah session tree ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE --observed
AH 2026-11-04T11:07:00Z info session.continued ses_01JD8Z4CT2N6R8V4W1X3Y5Z7MN @worker-1 exec-a c=c2.L:8f3be.H:b71e5~4: worker-1 continues ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE -> ah session show ses_01JD8Z4CT2N6R8V4W1X3Y5Z7MN
AH ended 2026-11-04T11:08:00Z done=3 killed=1 cleared=0 -> ah session list --status ended --launched-by @main
AH-CTL 2026-11-04T11:08:05Z snapshot input=2 provider=1 idle=1 c=c2.L:8f3c4.H:b71e9~4 -> ah session list --actionable --launched-by @main
AH-CTL 2026-11-04T11:08:06Z reconcile visibility changed since the cursor; discard the sessions you hold and rebuild from the set below
```

- The session id and `server` are printed in full (JSON and line agree) and only if
  they match `[A-Za-z0-9._:-]+` (else the line is dropped and counted in a
  `source.degraded` detail), since `follow_up` is built from them and an agent may
  run it. The cursor uses `[A-Za-z0-9._:~-]` and question and option ids use `[A-Za-z0-9._:-]`; a line with a value outside its set is dropped as above.
- A line whose event supersedes an earlier one is prefixed `AH~` for a retraction
  (the earlier need is over) and `AH=` for a replacement (it still holds, restated),
  and carries `of=<cursor>` naming the earlier line it retracts or replaces;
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
| Claude Code in Agent Harbor                       | Nothing: the bootstrapped monitor covers the sessions it launched. A hand-started `ah agent monitor` of the same scope runs beside it and receives the same events                                                                                                                                                                           |
| Claude Code outside Agent Harbor                  | Monitor tool, `ah agent monitor --launched-by <ALIAS\|ID>`, persistent                                                                                                                                                                                                                                                                       |
| Hook-delivered agents (Codex, Gemini CLI, Cline…) | Nothing: `ah agent notification-hook` drains the same scope as reader `hook:<session>`, and defers to an attached monitor stream of that session by its presence record (fleet notices are a distinct projection added to the hook with a protocol bump, since the drain notice refuses unknown keys; the hook needs the same sandbox route) |
| Any agent with a background-command facility      | Background command `ah agent monitor --launched-by <ALIAS\|ID> --until-event [--since <cursor of the last line read>]`; its exit wakes the agent, which re-runs it with the new last cursor (without `--since` the run returns at once while anything is actionable, § Resumption)                                                           |
| Any agent with a scheduler                        | Each wake: `ah agent monitor --launched-by <ALIAS\|ID> --snapshot`; to follow on without a gap, `--until-event --since <cursor on the snapshot line>`                                                                                                                                                                                        |

Two monitors over one scope deliver each event twice, once to each; that is the caller's choice and costs tokens.

Serves: FMON-AREQ1.

### Completing a session

```text
ah session complete <SESSION_ID>...
```

The operator needs a way to mark a session complete so its resources can be cleaned
up (FMON-AREQ14). Because an ended session can be resurrected (FMON-AREQ17),
complete is a **mark, not a destruction**. The semantics below are an author
proposal (D3):

- It applies to a session whose state is `ended`, whether or not its attention is
  actionable. A session that has not ended is refused, naming its state (stop it
  first with `ah agent kill`). **`lost` is excluded** (author proposal, D3): `lost` is
  the reconciler's finding that the agent process is gone with no recorded exit
  ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §4), which can be
  wrong, and `complete` tells the reaper the owner has finished with the session's
  resources, which would expose the uncommitted work of a live but wrongly detected
  session. `complete` is refused while the ending is only `lost` and accepted once
  the reconciler has confirmed it (the ending becomes `crashed` or `killed`); the
  early-cleanup rule below never applies to `lost`.
- **Who may call it** (FMON-AREQ19, FMON-AREQ20, FMON-AREQ21; the category name, the flag and its
  default are operator-approved). Completion is the new request category **`session.complete`**, added
  to the categories of [Organizational-Context.md](Organizational-Context.md):
  - **A human user** needs the grant on their org role for the session's project
    (`projects = [...]` scope, intersected as for every category); in a team
    workspace the person must also be a member of the session's team, and which team
    roles may be granted it follows the role grants (a `team_admin` or `member`
    role, by configuration), separate from `task.steer` (the Drive authority).
  - **An agent** (a capability-token or `AH_SESSION_ID` caller) is controlled by the
    **consent boundary**, not by a grant of its own: a new flag
    `allow_session_complete` on the `ConsentBoundary` of
    [Manager-Agent.md](Manager-Agent.md), with the effective permission the
    intersection of that flag and the grants of the person it acts for. Its value is
    `launched` (an agent may complete only sessions it launched, transitively; the
    approved default), `none`, or `any`. It is set like the `--auto-answer` knobs:
    `--allow-session-complete <launched|none|any>` / `AH_ALLOW_SESSION_COMPLETE`, a
    precedence-participating setting.
- **Refusal.** A call that is not allowed fails with a message naming the missing
  category or the boundary flag, exits 3 and changes nothing: the
  session stays actionable and in the standard views. A session the caller may not
  see is "no such session" (exit 1), not a refusal (§ Session visibility). With
  several ids each is handled on its own (§ The command, exit status).
- It records who completed it and when, ends the session's attention, takes the
  session out of the standard views and default snapshots at once instead of after
  the view-clearing delay, and emits an informational `session.completed`.
- It destroys nothing and is reversible: an in-place resume of a paused or dormant
  session clears the mark. A **continuation** (`resume --agent`) is a new session and
  leaves the mark on the original, which stays completed; the continuation has its own
  attention. A complete, resume and end cycle restarts `view_clear_after` and
  `resource_cleanup_after` from the new end (§ After a session ends). It tells the
  reaper the owner has finished with the
  session's resources, so the cleanup delay starts from the mark when that is
  earlier than the session's end plus the delay; the reaper
  ([Task-Resource-Management.md](Task-Resource-Management.md) § 4, which already
  publishes cleanup candidates as level-triggered inbox notifications) decides when
  and how, and this spec does not redefine its mechanism.

Answering a question or menu (`prompt --answer`) is governed in the same way for
agent callers: Drive, intersected with the consent boundary (§ Acting on events, Who
may answer).

Serves: FMON-AREQ14, FMON-AREQ17, FMON-AREQ19, FMON-AREQ20, FMON-AREQ21.

### After a session ends

An ended session passes through three stages, each later than the last (FMON-AREQ17).
The delays are configuration (§ Configuration) and their defaults are open (D3).

| Stage                 | What happens                                                                                                                                                                                                                                 | Owned by                                                                                       |
| --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| Ended                 | `ended` attention (actionable only for abnormal endings), in the standard views                                                                                                                                                              | this spec                                                                                      |
| View clearing         | After `view_clear_after` from the end, or at once on `ah session complete`, the session leaves the default `ah session list`, default snapshots and `--status ended` unless the caller asks (`--all`, or `--status ended --include-cleared`) | this spec                                                                                      |
| Resource cleanup      | After `resource_cleanup_after`, the reaper may reclaim the workspace view, branch and other working state, offered as cleanup candidates                                                                                                     | [Task-Resource-Management.md](Task-Resource-Management.md) § 4; this spec only names the delay |
| Recording persistence | The AHR recording outlives both. Retention is whatever the recording store's policy says; this spec adds none                                                                                                                                | the recording store (assumption: no spec for AHR recording retention was found; see D3)        |

**Resurrection.** Two verbs with two meanings, as
[CLI/session.md](CLI/session.md#ah-session-resume) defines them:

- **In place.** `ah session resume <SESSION_ID>` without `--agent` resumes a paused
  or dormant session: the **same** session id, the `SessionResumed` lifecycle event of
  [Session-Lifecycle.md](Session-Lifecycle.md), which the workspace feed already
  mirrors as `session.resumed`. The monitor reuses that name deliberately (an
  informational kind in the `attention` focus: the session is live again), keyed like
  every event by the origin's queue, epoch and id, with the deliverer in its detail.
  It clears a complete mark and re-enters snapshots with the current attention.
  Neither CLI/session.md nor Session-Lifecycle.md says whether a session in a terminal
  `ended` state is resumable in place (Dormant covers "after the agent exits"); this
  spec assumes an `ended` session with a recording is brought back by continuation,
  and treats in-place resume as the paused and dormant case (D3).
- **Continuation.** `ah session resume <SESSION_ID> --agent …` registers a **new
  session with a fresh id** whose `continuesFrom` is the original
  (`POST /api/v1/sessions/{id}/continuations`). The original stays ended, and stays
  completed if it was. A monitor sees the continuation join its selection:
  `session.continued` (the kind this spec adds, written once at registration, naming
  `continues_from`), then the continuation's own attention. Its launcher, incognito
  flag and starting resource set are inherited from the original (§ Membership), so
  it is in scope for exactly the readers the original was, and the visibility
  decision applies to it as to any session. Whoever ran the resume is recorded as
  `resumed_by`, never as launcher. No replay of the earlier ending. The continuation
  runs in the original's working directory (CLI/session.md), so the reaper must treat
  a live continuation as a holder of that workspace and not clean it up. That liveness
  rule is an assumption about [Task-Resource-Management.md](Task-Resource-Management.md)
  and a pending amendment (D3).

**Clearing is never silent.** The view-clearing delay is run by whoever owns the view:
the hub for the hub feed (it holds the end time of every session registered with it)
and the local daemon for the local feed. When it clears a session whose ending was
abnormal and not completed, attached monitors get an `AH~` retraction of the ending's
line (`of=` its cursor, reason `cleared`), and the clearing is counted as `cleared=<N>`
in the `AH ended` line of the next attach that carries a cursor (§ Snapshot). A
normally ended session was never actionable and clears without a line. A reader that
attaches later without a cursor learns of abnormal endings older than the window from
nobody, which § Snapshot states; that is the price of keeping no store of results
(FMON-AREQ15).

Serves: FMON-AREQ17.

### Acting on events

Every line carries the session's full server id and executor; session commands on
that id route through the local daemon to the right executor
([CLI/session.md](CLI/session.md#ah-session-list)).

| Attention                       | `follow_up`                       | Then                                                                                                     |
| ------------------------------- | --------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `input`, `provider` with a menu | `ah session show <id>`            | text: `ah session prompt <id> "<text>"`; menu or approval: `ah session prompt <id> --answer <option id>` |
| `provider`                      | `ah session show <id>`            | prompt to resume after the cause clears                                                                  |
| `stalled`                       | `ah agent evidence show <bundle>` | `ah session logs <id> --tail`, `ah agent kill`                                                           |
| `idle`                          | `ah session report <id>`          | wait for the draft/answer timeline, or `ah session prompt` first                                         |
| `ended` (abnormal)              | `ah session report <id>`          | new work via `ah session prompt`, or `ah session complete <id>`                                          |
| `degraded`                      | `ah session tree <id> --observed` |                                                                                                          |
| `executor`, `unknown`           | `ah executor show <executor>`     |                                                                                                          |

`ah session attach <id>` works for a person at any time.

**Answering a question or modal menu.** A text prompt cannot dismiss a modal menu.
The operator's design (2026-11-04): the machinery that notices the question
remembers the possible answers; the agent is asked to answer in terms of the ids
Agent Harbor issued; once the answer is given, the remembered question is verified
to still match the state of the third-party agent TUI. The answering agent therefore
does not enforce safety rules; they come from the protocol.

```text
ah session prompt <SESSION_ID> --answer <OPTION_ID> [--text <TEXT>]
```

**The question record.** When a detector notices a question or menu (state `input`,
or `provider` with `menu: true`), the daemon on the session's executor stores a
_question record_: a question id, the option ids it offers with their labels, the
fingerprint of the screen-model region it was derived from (the prompt text
**including its subject**, the command, file or tool the question is about, and the
option list; not the highlighted row), the agent TUI kind and version, and a kind
(`choice`, `confirm`, `text`, or `unrecognized` when the TUI shows no option list
the recognizer understands, which includes a multi-select menu in the first slice). The monitor line shows the options as software-issued
ids (§ Line format), for example `q=q7 opt=a1:Yes a2:No a3:Skip`. Option ids are
opaque to the agent and come from a per-session counter that never repeats within
a session epoch and is **persisted with the session record in the daemon database**, so a daemon restart cannot reissue `a1` for a different option, and `a1` names that option of that question and no other: **an id is
itself the staleness check**, and a stale one cannot name a live option. A free-text
field is offered as an option too (`a4:<text>`), answered with `--answer a4 --text
"..."`. The public part of the record travels with the attention
state: ids and kind to every reader who may see the session, labels only to readers
who hold Drive (§ Attention). The fingerprint stays on the executor, which does the
verifying against its own screen model and never trusts the hub's relayed copy.

**One instance, continuously open.** A record names one _instance_ of a question, not
a text. The daemon tracks the question from the recorded PTY stream and ends the record
at the first redraw in which the menu is absent (answered, dismissed or replaced), so
an identical-looking question that appears later is a **new instance with a new
question id and new option ids**, and a slow monitor's old id can never match it even
though the text is the same. If two instances cannot be told apart on the screen (the
menu was never seen to close), the older record is superseded and an answer by its
ids is refused as `stale_question`: it fails closed.

**Lifetime.** The option counter and the answered-question records live in the daemon
database with the session record. A record lives while its instance is open; an
answered record is kept for `answer_grace` (default 10 minutes, author proposal, D7)
after the instance closes, for idempotence and for the `already_answered` reply, and
after that an id is refused as `stale_question` ("expired" means beyond the grace,
not a separate error). Records are bounded by the grace and never outlive the session
record.

**Answering.** The agent gives one option id (`--answer`), plus `--text` for a
free-text option. It does not give a question id, a screen position, or keys. The
daemon on the executor (the id may be answered from any executor through the hub, as
for every action in § Acting on events):

1. **Resolves the id** to the stored record. An unknown, expired or superseded id is
   refused as `stale_question`; the reply carries the current record.
2. **Takes the session's terminal-input lock.** Every writer of the PTY takes the
   same per-session lock: this command, a person's `attach` input (relayed by the
   daemon) and the other prompt paths. A person's keystroke that arrives while a
   sequence holds the lock waits behind it, and one that arrived earlier changed the
   screen, which the next step sees. Under the lock the daemon first processes the PTY
   output it already received.
3. **Re-verifies the remembered question** against the live screen model: the
   recognizer, run on the settled screen (no PTY output for `menu_settle`, 100 ms, at
   most 2 s, else `unsettled`), must still find a question with the same fingerprint,
   the same TUI kind and version, and the named option.
4. **Translates the option id into keystrokes through the adapter.** The mapping from
   option to keys is owned by the agent's TUI adapter, not by this spec: it is the
   _Driving_ step of the
   [Third-Party-Agent TUI Question Model](Agent-Question-Automation.md#third-party-agent-tui-question-model)
   (arrows and Enter for choice lists, text and Enter for free form, `y`/`n` for
   confirmations) over the TUI-driven answer transport
   ([Answer transports](Agent-Question-Automation.md#answer-transports)). The adapter
   **navigates from the live highlight** it reads at send time, so an attached person
   who moved the cursor after the agent looked does not make the agent select a
   different option.
5. **Verifies during sending.** Before every key it repeats steps 2 and 3, sends the
   next key only after the screen settles, and after the last key confirms from the
   updated screen model that the selection took effect (`confirm_landed` of the
   recognizer, same section).
6. **Fails closed and tells the agent.** On any mismatch (`stale_question`,
   `no_question`, `unsettled`, `no_such_option`, `not_landed`) it sends nothing
   further and replies with the keys already sent (if any) and the **current**
   question record in the monitor's line format, with its new ids, so the agent can
   adapt. The command exits 3 (§ The command, exit status). There is no retry and no
   `--force`.
7. **Is idempotent for a repeated id.** Answering an id whose question was already
   answered with that option sends nothing and succeeds (`already_answered`); with a
   different option it is refused and names the recorded answer. A retry after a lost
   reply therefore cannot press a key twice. **Two callers** answering one question
   (two monitors' agents, or an agent and a person) are serialized by the input lock:
   the first answer wins, and the second is `already_answered` (same option) or is
   refused naming the recorded answer (different option); neither sends keys.
8. **Records** the caller, the question id, the option id and the result in the
   session history. Who may answer is below.

**Free text is data, not keystrokes.** `--text` is rejected (exit 2, nothing sent)
if it contains a control character (any C0 or C1 control, including ESC, newline,
carriage return, tab and DEL) or is longer than `answer_text_max` (default 1000
characters, author proposal, D7); multi-line input is not supported in the first
slice. The adapter delivers it as a bracketed paste when the TUI has enabled
bracketed paste (so nothing in it can be interpreted as a key), and otherwise as
printable keystrokes; it then checks from the screen model that the field shows
exactly that text, and only then sends the final Enter (`not_landed` and nothing
further if the field differs).

**Who may answer.** A human needs Drive, `task.steer` for the session's project per
[Session-Sharing.md](Session-Sharing.md). An **agent** caller (a capability-token or
`AH_SESSION_ID` caller) needs Drive **and** the consent boundary that governs
answering for the Manager, `allow_answer_blocking` (`--auto-answer questions` or
`permissions`,
[Agent-Question-Automation.md](Agent-Question-Automation.md#mapping-onto-consentboundary)),
the effective permission being the intersection, exactly as for `complete`. A manager
configured `--auto-answer none` therefore cannot approve a worker's permission
prompt through `--answer`. A `login_prompt` is never answered by an agent caller
(credentials are entered by a person or by the credential automation), and a
third-party agent's own destructive-command confirmation is answered only under the
`safety-prompts` category and its gate
([Agent-Safety-Prompts.md](Agent-Safety-Prompts.md)), never by plain `--answer`. A
refusal exits 3 as `denied`.

**Raw keys.** A question of kind `unrecognized` (a TUI with no recognized option
list) shows `q=<id> opt=-`. Only for that case the spec keeps an escape hatch,
`ah session prompt <SESSION_ID> --keys <KEY>... --question <QUESTION_ID>`, where the
question id binds the keys to the remembered question, with the same lock and
verification (steps 2, 3 and 5) and the same Drive and consent-boundary requirement, but no adapter mapping; it accepts `Escape` or a
single printable character and refuses navigation keys. Whether to keep it at all is
open (D7). `--select`, `--prompt-id` and positions are not part of the surface.

A residual window remains by nature (the agent's UI is a separate process): output
arriving between the final screen read and the write of one key. Per-key
verification and the lock bound it to that single key; the spec does not claim zero.
`ah agent send-keys <COMMAND_ID>` ([CLI/server.md](CLI/server.md#ah-agent-send-keys))
is a different, existing command that types into a background command; this one
addresses a session's own terminal and is verified against its question. The request
travels to the executor on the daemon channel (§ Architecture, step 2).

**Dependency.** The recognizer and driver exist today only as golden-tested pure
functions with no production caller (`crates/ah-scenario-format/src/agent_question/tui.rs`;
[Agent-Question-Automation.md](Agent-Question-Automation.md) § Status & Known Gaps,
wiring is its M12 deliverable, per-agent coverage M13, real-agent E2E M14). This
answering path is built on that wiring and covers the agents it supports.

Serves: FMON-AREQ6.

### Configuration

```toml
[monitor]
source_timeout = "90s"   # silence after which an executor or feed is unknown
burst_fold     = 5       # same-kind-same-cause events folded into one line
fold_window    = "2s"
disk_low       = "5GiB"  # executor.problem threshold per session volume
menu_settle    = "100ms" # quiet time on the PTY before the next menu key (at most 2s)
answer_text_max = 1000   # longest --text accepted, in characters
answer_grace   = "10m"   # how long an answered question record is kept for idempotence
view_clear_after       = "24h"      # ended sessions leave the default views after this
resource_cleanup_after = "7d"       # the reaper's delay after the end; owned by Task-Resource-Management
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
route of § Architecture, point 5, which does not exist today.

**Depends on proposed specs.** Several things this spec leans on are themselves
unapproved, so they are assumptions until those are approved:
[Inbox-Prioritization.md](Inbox-Prioritization.md) and [CLI/inbox.md](CLI/inbox.md)
(both `☐ Proposed`; `--launched-by` and the inbox item for an ended turn come from
them) and [Agent-Question-Automation.md](Agent-Question-Automation.md) (the answering
timeline, proposed 2026-10-21). Until they are approved the `idle` row of the
attention table has no detector and `--launched-by` has no recorded relation; the
first slice (§ Implementation gap) is written to need neither idle nor the inbox.

**Pending amendments** (not yet made, each needed before implementation): REST
`/api/v1/feed/*` in `REST-Service/API.md`; the recorded launcher session id (and the
alias successor of a rolling restart, [Manager-Agent.md](Manager-Agent.md)
FM-AREQ24) on the session registration and the REST session object; a daemon-channel
request for the verified key send, beside the requests of Auto-Daemonization item 6;
the widened list of what a server learns in that item (resource ids, launcher id,
incognito flag; § Architecture, step 2); the capability-token route in
`Sensitive-Data-Sources.md`; per-instance monitor presence rows in the channel spec (a heartbeat per
monitor, withdrawn per monitor; the proxy bootstrap reads "any row fresh"); the full synopsis of `ah agent monitor` in the channel
spec; the hook protocol bump; new kinds in the Triggers table's immediate list; four
amendments to the team ACL specs, none made here: [Organizational-Context.md](Organizational-Context.md)
(§ Request categories gains `session.observe` and `session.complete`; § Consent-boundary
mapping gains their rows; § `org` configuration schema gains the `data_sources` scope key
on `[[org.roles]]`), [Manager-Agent.md](Manager-Agent.md) (§ The consent boundary gains
`allow_session_complete`, default launcher chain only, with its `--allow-session-complete`
knob), [Session-Sharing.md](Session-Sharing.md) (§ Access Control, Baseline: `session.observe`
gates observation, `task.steer` still gates Drive) and
[Organizations-and-Teams.md](Organizations-and-Teams.md) (§ Membership and Access: the
fleet stream's viewer-or-above gate); the `--incognito` launch flag
in `CLI/session.md` and the REST launch fields; the rename of `ah ask --incognito` to
`ah ask --private`, made in the specs that name it and pending in the code
(`crates/ah-cli/src/ask.rs`); and the extended meaning of
`--since` (a cursor, beside the inbox's event id) and of `--executor` (globs,
repeatable, beside `attach --executor <ID>`), noted in `CLI/inbox.md` and
`CLI/session.md`.

Further pending amendments from the review of 2026-11-04: per-instance
`monitor:<instance>` and `monitor-delivered:<instance>` rows, with the note skipping at
the minimum over live instances (channel spec); the kinds `session.continued` and
`session.resumed` in the channel spec's kind list and in the Triggers table; the hub's
internal `visibility.lost` markers and encrypted feed positions (`REST-Service/API.md`
feed endpoints); copying `launched_by` to a continuation and recording `resumed_by` at
registration, and a live continuation holding its original's workspace against the
reaper ([CLI/session.md](CLI/session.md#ah-session-resume),
[Task-Resource-Management.md](Task-Resource-Management.md)); and the label rule for
question records on the REST session object (labels only for Drive).

Amendments made with this draft, all marked draft: the channel spec (many-session
form; new kinds; delivery to a launcher on another executor is by the feed, since a
queue lives in one executor's database), `CLI/session.md` (selectors, `attention`,
`complete`, `prompt --answer`), `CLI/inbox.md` (selectors), `Manager-Agent.md`
(FM-AREQ16 and the Triggers table).

## Open Decisions

The operator's 2026-11-04 decisions are in § Authoritative Requirements and are no
longer open. What remains are author proposals the operator should confirm or
change; the draft implements the first option of each.

**D1. Visibility edge cases, reader identity and the incognito flag.** The
operator's Rules 1 and 2, the launcher exception and the flag spelling are fixed.
Proposed: the hub evaluates per event _(recommended; the alternative is origin
evaluation, stricter and harder to keep consistent)_; the decision takes the
reader's session id as well as its principal, and the launcher exception is evaluated
on that session's launcher chain only (for a person at a terminal, on what they
launched); a set that grows or a session that turns incognito hides it from affected
readers with one reason-free `session.hidden` line from a running monitor, or a
`reconcile` after a restart; the one definition of the incognito audience is the
launcher chain plus those who may drive it, and incognito still requires Rule 1 of
drivers; Rule 2 does not bypass the team gate.

**D2. Details of the approved access design.** The design itself is approved
(FMON-AREQ21): team membership gate, `session.observe` over every project, a
`data_sources` scope key, incognito and the launcher exception on top, evaluated by
the hub per event from the organization configuration. What remains are details:
which team roles count as the "viewer or above" gate for a session whose team has
custom roles; how a repository maps to a project when it belongs to several (this
draft requires the grant for every project it maps to); whether `session.observe`
is implied by `task.steer` (this draft says no, for the reason in § Session
visibility, so a role that may steer must also be granted `session.observe`); and
whether a team workspace needs privileges beyond Drive for `prompt --answer` (this
draft keeps Drive = `task.steer` per Session-Sharing.md, intersected with the
consent boundary for agents). Also open: (a) with no access rules configured every
team member is an observer, and `ah health` says so _(recommended: a single-team OSS
hub works with no setup; the alternative is deny-all until configured)_; (b) option
labels and question text go only to readers who hold Drive _(recommended: they come
from the agent's screen; the alternative is to show them to every observer)_; (c) the
role key is spelled `data_sources` as the operator approved, whereas
Sensitive-Data-Sources.md spells its table and grant `data-sources` and the org
schema mixes `constraints_spec` with `about-file`; the alternative is `data-sources`;
(d) the `data_sources` glob matches the whole source name and `*` crosses colons.

**D3. Semantics of `ah session complete`, the ending lifecycle and its delays.**
Approved by the operator and no longer open: completion is the request category
`session.complete` for humans, bounded by the consent-boundary flag for agents whose
default is launcher-chain only. Still open author proposals: (a) `complete` is a
reversible mark on an `ended` session: attention ends, the session leaves the
standard views at once, the reaper is told the owner has finished, nothing is
destroyed, `session.completed` is emitted _(recommended)_; (b) also usable on a
running session, which then stops it; (c) complete is a lifecycle feature specified
elsewhere and this spec only references it; (d) `lost` is refused until the
reconciler confirms it, and is excluded from early cleanup. A normal ending
(`completed` with `outcome: done`, or `killed`) is **not** actionable and appears
once as an event; only abnormal endings wait for `complete` or the view-clearing
delay _(recommended: otherwise a 200-worker campaign leaves 200 entries in every
snapshot)_. **Resurrection:** in-place resume (`session.resumed`, reused from the
lifecycle) is the paused and dormant case; an `ended` session with a recording comes
back as a continuation (a new id, `continuesFrom`, `session.continued`) whose
`launched_by` is copied from the original, with `resumed_by` recorded separately; the
continuation inherits incognito and starts with the original's resource set; whether
an `ended` session can also be resumed in place is not stated in the lifecycle specs;
a live continuation must hold its original's working directory against the reaper
(assumption about Task-Resource-Management.md). Delay names and defaults:
`view_clear_after` 24h, `resource_cleanup_after` 7d (owned by the reaper;
Task-Resource-Management.md has no per-session default and may prefer its own name),
and recording retention left to the recording store, because no spec for AHR
recording retention was found (assumption: one is needed, or the operator knows where
it lives). A complete, resume and end cycle restarts both timers. Also open: the
`--all` and `--include-cleared` spellings, the flag spelling `allow_session_complete`
and its CLI form, and whether `resume` of a cleaned-up session may rebuild from the
recording alone.

**D4. Outside-session scope, recovery by state and presence.** The command refuses
without `--launched-by` or `--session` (as drafted). Alternative: also accept a lone
`--executor` or `--status` as a fleet-wide scope, relying on the visibility decision
to bound it. Reader slots, `--name` and `--takeover` were removed in answer to the
operator's question; `--since <cursor>` is kept (operator-confirmed). Settled by the
operator: stateless coexisting monitors, and the actionable set printed at every
attach. Open for confirmation: (b) presence means "at least one live monitor", with
per-instance heartbeat **and** delivery rows and the note skipping at the minimum over
live instances, a pending amendment of the channel spec; (c) `--snapshot` is kept
because it is that same output without streaming, the form for a scheduled wake that
cannot hold a process, and could be dropped in favour of `--until-event` alone; (d)
the `AH ended` count line on attach, and a no-cursor loss of endings older than the
window (the price of keeping no store of results).

**D5. Focus groups.** `attention`, `executor`, `journal`, `info`, with the default
`attention,executor,journal`, and `--focus` replacing the retired `--include-info`.
Names and grouping are proposals.

**D6. Default format flip.** The default is `line` for all scopes and the line gets
a second shape for events without attention and an `[external]` marker for
agent-produced text. Parsers need `--format json`; release notes announce it.
Alternative: keep `json` the default where the output is not a tool result.

**D7. Menu answering details.** The design is the operator's (2026-11-04) and is not
open: a question record stored by the detector, option ids issued by the software, one
`--answer <OPTION_ID>`, adapter-owned key mapping navigating from the live highlight,
verification before and during sending, fail closed with the new record, idempotent for
a repeated id. What remains: whether to keep the raw `--keys ... --question <ID>`
escape hatch for TUIs with no recognized option list (recommended: keep, for that case
only); the option-id form (a per-session counter, `a1`, persisted); the `menu_settle`
of 100 ms (at most 2 s); exit 3 on a refusal and no retry (alternative: one retry
against the new record); a multi-select menu being `unrecognized` in the first slice
(alternative: a `multi` kind with set semantics); the `answer_grace` of 10 minutes and
the `answer_text_max` of 1000 characters; the free-text rules (no control characters,
bracketed paste where enabled, field verified before Enter); and that an agent caller
needs `allow_answer_blocking` as well as Drive, with `login_prompt` never answered by
an agent.

**D8. Workspace feed as a focus.** (a) Keep session attention a separate feed with
the workspace feed (commits, plans, issues) unchanged, and add it later as a
`workspace` focus of this command _(recommended)_. (b) Fold session attention into
the workspace feed's one ordered log.

**D9. Fold rules.** `burst_fold` 5, fold window 2 s, the cause definition, and the
never-fold list (`input`, anything with a `question`, `idle`). The operator's goal
is the fewest tokens; a lower threshold folds more.

**D10. Proposed numbers and vocabularies.** `source_timeout` 90 s, `disk_low`
5 GiB, the 400-character line cap, the 40-character label cap, the 10 000-key dedup
bound, the 8-feed cursor bound, the 100 ms settle, the attention precedence order and
the reason vocabularies are the author's proposals, as is the opaque, principal-bound
encryption of server positions in the cursor (the alternative is a plain `seq`, which
leaks the hub's event rate to every reader). The exit-status numbers (§ The command)
are also author proposals, accepted by the operator as any sound choice.

**D11. Idle presentation.** An ended turn shows as `idle` attention carrying the
inbox item's stage (`waiting|drafted`), with an informational line when it is
answered. Alternative: report it only as the inbox item, with no `idle` state.

**D12. Command surface choices.** `--json` is an alias of `--format json` (to match
`ah session` and `ah inbox`); the answer flag is `--answer`, since `--prompt <TEXT>`
already means a text prompt in `CLI/session.md`; `--snapshot` stays because it is the
only way to get a cursor consistent with the stream (stateless, idempotent), otherwise
`ah session list --actionable` would replace it; `--until-event` stores nothing and
continues from `--since <cursor>`; the sandbox-route failure is exit 1 and a refused
or denied call exit 3. The extended meaning of `--since` (cursor) and `--executor`
(globs, repeatable) is noted in the other CLI specs.

**D13. Assumed prerequisites.** The recorded launcher session id (and an alias's
successor chain across a rolling restart) is assumed, not shipped; so is the daemon
route for sandboxed fleet scope. The draft lists both as pending amendments. The
alternative is to specify them first as their own change.

**D14. Restart and reconciliation.** The cursor carries a visibility-loss count. A
restart whose count is stale prints `reconcile` and the snapshot and names no session
_(recommended: it confirms nothing to a reader who lost access)_; the alternative is
for the hub to remember what each reader was shown, which is state of its own. The
`AH ended` count line on attach and the loss of older endings without a cursor are
D4(d).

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
   its key; a late lower id is delivered, not dropped, including when higher ids
   from the same origin already reached the hub and the reader (no hub-computed
   watermark may pass an id still in an origin outbox); watermarks come only from the
   origin; a daemon posting for a session it did not register is rejected; connections
   are only ever outbound to the hub. **Epoch handover:** a session moved to another
   executor with unsent events in the old outbox: those events are accepted once,
   and a late attention upsert from the old registrant never overwrites the new
   level (`(epoch, version)`). **Cross-executor parent:** a child on one executor
   and its launcher on another: the event is written to the child's journal under
   one key and the launcher's reader gets it once; the same-executor child's
   `session.finished` reaches the manager once across the own-queue and fleet parts.
7. **Resume (property test):** kill a monitor at random points: restarted without a
   cursor it prints the actionable set and then live events, so nothing that still
   needs action is lost; restarted with `--since <cursor>` of the last line read it
   continues exactly, with no gap and no duplicate; repeats are recognizable by
   cursor. For `--until-event`: kill the agent after the event printed and before it
   was read, re-run without `--since`, and the actionable set (or the same event) is
   printed again; with `--since <cursor>` only newer events print. Nothing is stored
   under a name.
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
    capability-token route; where the route is absent the default scope prints
    exactly one `scope.narrowed` line and streams the own queue, and an explicit
    selector exits 1 naming the route; no case narrows silently.
14. **Line format:** golden lines for all shapes (including `AH ended`, the `reconcile` control line, a provider menu with `resumes_at`, `idle` with `inbox`, `degraded` with `count` and `session.continued`), each carrying `c=` (and `q=` and `opt=` where
    a question is open; `AH~` and `AH=` carry `of=` naming the line they retract or
    replace); an alias with newlines, ANSI escapes or an instruction-like sentence
    prints `?`; an `[external]` summary is marked; a 10 KB summary keeps ids and
    `follow_up`; a cursor outside `[A-Za-z0-9._:~-]`, or a question or option id outside `[A-Za-z0-9._:-]`, drops the line; the
    snapshot collapses to one line carrying the continue-from cursor; a repeat after
    a crash prints the same `c=`.
15. **Default format migration:** with no `--format` the output is line text and
    every in-repo parser (`monitor_bootstrap_harness`, `agent_monitor`) passes
    `--format json` and still decodes one object per line; the bootstrap command
    string is unchanged.
16. **Visibility:** with `[[org.roles]]`/`[[org.people]]` fixtures and `team_members`
    a reader sees a session only when it is a `viewer` or above on the session's team
    **and** its role holds `session.observe` for every project the session's
    repositories map to **and** names every data source the session's grant touches in
    `data_sources`; one missing project, one missing data source, a non-member with
    all grants, and a member with `task.steer` but no `session.observe` each hide it;
    a role grant and a person's role both work; a session with an empty resource set
    is visible to every reader admitted to the workspace and an incognito one only to
    its launcher chain and drivers who also satisfy Rule 1; the launcher exception: a manager sees its worker although the
    manager's principal is not granted the worker's resource, and a bootstrapped
    session-bound monitor presents its launching user's principal; when a session
    reads a restricted source or turns incognito, the affected reader gets exactly
    one reason-free `session.hidden` line and loses it from snapshots and later folds;
    a configuration change that removes a grant does the same; the decision is
    evaluated at the hub per event, and a stub policy swapped in through the seam
    changes the outcome. **No leaks through side channels:** an `executor.*` event
    `affects` count and ids cover only the sessions that reader may see, and an
    executor with no visible session produces nothing for that reader; a per-session
    `feed.gap` is not forwarded to a reader that fails the decision; `launched_by`
    is omitted when the launcher is hidden from that reader; a fold line never names
    or counts a hidden session; a journal entry naming a hidden session is withheld;
    `--executor <hidden-executor>` selects nothing; the local feed and `--local`
    apply the cached rules so a revoked reader does not see the session through them.
17. **Cross-executor action:** event on executor A, `show|logs|prompt|attach` from
    executor B by the id in the line.
18. **Question answering:** in the scripted TUI, the detector stores a question
    record and the line shows `q=` and `opt=` with option ids; `prompt --answer
<id>` dismisses the menu with the keys the adapter maps, and the screen model
    confirms the selection; **no other input:** no question id, position or keys are
    needed. When the screen changed before the call (a different question) it sends
    nothing, exits 3 and prints the new record with its new option ids, after which
    answering with a new id succeeds and the old id is refused as `stale_question`;
    a change between two keys of a sequence stops the sequence and reports the keys
    already sent; **a question delivered but not yet read:** the next question's
    options are delivered to the pipe, the agent answers with the old option id, and
    nothing is sent (the id names only its own question); **a person moves the
    cursor:** an attached person moves the highlight between the agent's read and its
    call, and the answer still selects the named option because the adapter navigates
    from the live highlight; **idempotence:** the same option id twice sends the keys
    once and the second call succeeds as `already_answered`, a different option for
    an answered question is refused naming the recorded answer; a person's attach
    keystroke during a sequence waits behind the input lock; a hub-relayed stale or
    forged record cannot cause a send (the daemon verifies the fingerprint against its
    own screen model); `unsettled`, `no_such_option` and `not_landed` fail closed;
    free-text: `--answer <text option> --text "..."` types the text and confirms; for
    an `unrecognized` question `--keys ... --question <id>` is accepted only with that
    id and refuses navigation keys; a TUI kind or version different from the record's
    is refused.
19. **Complete:** `ah session complete` on an `ended` session removes it from the
    snapshot, emits `session.completed`, tells the reaper the owner has finished and
    requires the `session.complete` grant; on a running session it is refused.
    **Quiet fleet:** two hundred workers finishing with `outcome: done`
    leave an empty default snapshot and `--until-event` blocked; a crashed worker
    stays until completed.
    19a. **Who may complete:** an agent caller (capability token) is refused when
    `allow_session_complete = none`, and under `launched` for a session it did not
    launch, with a message naming the boundary flag, exit status 3, and the session
    still actionable and in the views; the same agent completes a session its
    launcher chain reaches under `launched`, and any session under `any`; a human
    user whose role holds `session.complete` completes any ended session whatever
    the agent flag; a human without the grant is refused although they may drive the
    session (`task.steer`); in a team workspace a non-member with the grant is
    refused; the effective permission is the intersection of the flag and the
    acting person's grants.
    19b. **Ending lifecycle:** a `done` session older than `view_clear_after` is absent
    from default `ah session list`, snapshots and `--status ended`, and present with
    the inclusion flag; `complete` clears it at once and deletes nothing (the
    workspace, branch and recording are intact; the reaper is only told); `complete`
    is reversed by an in-place `ah session resume` of a dormant session (which emits
    `session.resumed` with a fresh key); resuming a cleared-out `done` session whose
    resources were already cleaned up is a continuation (`resume --agent`): a new id,
    `session.continued`, delivered to a monitor that had settled the ending, and the
    continuation joins snapshots under the visibility rules (including the launcher
    exception) while the original stays ended and completed.
20. **Refusals:** no selector outside a session lists the options; `--database` with
    a fleet scope other than the lone own-session form; a bare integer `--since`
    with a selector.
21. **Coexistence:** the bootstrapped monitor and a hand-started `ah agent monitor`
    of the same scope both run and each receives every matching event once; neither
    exits, takes over or is restarted in a loop; killing one leaves the other
    streaming. **Heartbeat:** with two own monitors of one session, killing one
    leaves presence true (the proxy does not bootstrap a third), and killing both
    makes it stale after 30 seconds so the next response bootstraps one; presence is
    per instance, not a shared row.
22. **Attention precedence:** a session with an open menu and `disk_low` is `input`
    with `also: executor/disk_low`; the same session after the prompt is answered is
    `executor`; `unknown` replaces a stale `input` after `source_timeout`; a
    transition of `idle` in `also` emits its own event.
23. **Focus:** `--focus` filters the own-queue part by the same groups; without it the
    own queue is unfiltered; journal entries follow the journal's owning session's
    visibility.
24. **Folding timing:** four same-kind events inside the window print individually
    when it closes, five fold; events that need a reply are never held; a fold's
    ids are full and capped with `+K` at the line cap.
25. **Lazy fleet part:** a leaf worker's monitor opens no feed subscription until it
    launches a session.
26. **Restart and visibility:** a session hidden from the reader while its monitor
    was down: the restart with `--since <cursor>` prints `AH-CTL reconcile` and the
    snapshot and names no session; a session granted to the reader after the cursor
    is not replayed from before the grant (only its snapshot line appears); replay
    never delivers an event the reader may not see under today's rules; a running
    monitor still emits one reason-free `session.hidden` for a session it showed; a
    cursor of another principal is refused with `feed.gap`; two cursors of one
    principal reveal no event rate (server positions are opaque), the cursor stays
    under 64 characters, and a ninth feed is refused (exit 1).
27. **Endings:** a monitor restarted without a cursor prints the actionable set and
    one `AH ended` count line (per outcome, with ids when at most five); with a cursor
    the count since it plus `cleared=`; a crashed worker cleared by the view-clearing
    delay produces an `AH~` retraction on attached monitors, run by the hub for the
    hub feed and by the local daemon for the local feed; `complete` of a session whose
    ending is only `lost` is refused with exit 3 and accepted once confirmed, and
    early cleanup never applies to `lost`.
28. **Re-arm loop:** with a crashed worker still actionable, `--until-event` without
    `--since` returns at once on every run (documented), with `--since <cursor>` it
    blocks until a newer event; the first run's snapshot line carries a usable
    cursor; a worker ending `done` while the agent was away is reported once as an
    event, and in the `AH ended` count of the next attach.
29. **Question safety:** `--text` with a newline, ESC or another control character, or
    longer than `answer_text_max`, exits 2 and sends nothing; free text reaches a
    bracketed-paste TUI as a paste and the field is verified before Enter; a label
    containing `a9:Wipe everything` is sanitized and quoted and `a9` is not an option
    id; a question that closes and reappears with identical text gets a new question
    id and the slow monitor's old option id is refused as `stale_question`; a question
    whose subject (the command or file) differs but whose text is the same is a new
    instance; a multi-select menu is `unrecognized`; the option counter survives a
    daemon restart (no `a1` is reissued); two callers answering one question send keys
    once, the second getting `already_answered` or the recorded answer; an answered
    record is kept for `answer_grace` and then refused; an observe-only reader's line
    has `kind` and `opts` and no labels; an agent caller without
    `allow_answer_blocking` is refused (exit 3, `denied`) although it holds
    `task.steer`, a `login_prompt` is never answered by an agent caller, and a safety
    prompt is not answered by plain `--answer`.
30. **Continuation:** `ah session resume --agent` of an ended worker registers a new
    session with `continuesFrom`, `launched_by` copied from the original and
    `resumed_by` set to the caller; the manager's `--launched-by` stream receives
    `session.continued` and the continuation's attention; incognito is inherited and
    the starting resource set is the original's; the original stays ended and stays
    completed; an in-place resume of a dormant session emits `session.resumed` and
    clears a complete mark; the view-clearing and cleanup delays restart from the new
    end; the reaper does not clean up a workspace a live continuation uses.
31. **Presence and delivery:** two own monitors, one started with `--since now` and
    its stdout discarded: the note does not skip events the other monitor has not
    delivered (the minimum over live instances); killing one monitor leaves presence
    true, killing both makes it stale after 30 s; a second monitor over the own queue
    does not re-deliver an event the note already delivered, while its fleet part
    delivers everything that matches.
32. **Access defaults and names:** a hub with no `session.observe` and no
    `data_sources` anywhere admits every team member as an observer and `ah health`
    says so; the first role carrying `session.observe` puts the rules in force;
    `data_sources = ["directory:*"]` covers `directory:finance` and not
    `endpoint:analytics-db`, and `llm-chat-history:*` covers
    `llm-chat-history:gemini:alice@corp.example`; Rule 2 does not show a resource-less
    session to a non-member of its team, nor a resource-less personal session to
    another user; a sandboxed worker with its user's principal does not see sessions
    the user's other managers launched (the exception is on its session chain) while
    a person at a terminal sees what they launched; `show|prompt|complete` on a
    session the caller may not see answers "no such session" (exit 1), and on a visible
    session it lacks the privilege for exit 3; `complete a b c` with `b` unknown and
    `c` refused marks `a`, reports each failure and exits with the highest-ranked one.

## Implementation gap

Everything above is unimplemented. The first slice making the common case work:
the local feed and merge in the daemon, the default scope, `session.awaiting_input`
and `session.finished` attention (existing kinds, so no idle detector or inbox
dependency), `--format line` as the default with cursors in the lines, and the
`scope.narrowed` line wherever the sandbox route is missing. The sandbox route is
the item that decides whether that slice works for sandboxed managers at all; it is
either part of the first slice or the slice documents that sandboxed managers get
`scope.narrowed` until it ships. The hub relay and the visibility decision, provider
and idle detectors, executor events, `complete` and daemon-verified `--answer`
(the question record) follow, on the recognizer wiring of the question-automation spec.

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
