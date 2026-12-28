<!--
SPDX-FileCopyrightText: 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Fleet Monitoring (`ah agent notifications` over many sessions)

> **Status:** Draft, awaiting operator approval (revised 2026-11-05 after review
> of the operator's decisions of 2026-11-04). Nothing here is implemented. No person has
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

- **Scope.** `ah agent notifications` selects _many_ sessions with the selector flags
  `ah session list` and `ah inbox` share. Run with no flags inside an Agent
  Harbor session it streams the session's own queue **and** the sessions it
  launched, transitively. Only properties the substrate records mechanically are
  used for selection; agents are never asked to label anything.
- **Attention.** Every session has an `attention` state: the substrate's answer to
  "does this need someone, and what kind of reply". Events are the edges; a
  snapshot is the level.
- **Transport.** Federated hubs are stars: every executor's daemon holds an
  outbound connection to each hub its sessions are routed to (the centre of a
  star), and information flows both ways over it. Each daemon keeps per-session
  queues as the source of truth and relays everything to the hub through a durable
  outbox. The reader's daemon merges its
  local sessions with the hub feed for each attached monitor. Monitors are
  independent and keep no stored position: a restarted monitor recovers the
  actionable set on attach and resumes with `--since <cursor>` without skipping an
  event.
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
architecture, the visibility seam, the `ah agent notifications` surface and line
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
- Changing the inbox beyond the selectors and the ended-turn item this spec relies
  on (§ Dependencies), and any operator's own tooling or machines
  ([Manager-Agent.md](Manager-Agent.md) FM-AREQ15).

## Authoritative Requirements

Every requirement is `[status:proposed]`, as its heading says: no person has
approved the spec. FMON-AREQ1, 2, 3, 5, 6 and 9 restate the operator's request of
2026-11-03 ("the right architecture, and the right CLI flags for `ah agent notifications`,
so it's very easy for every agent to set up monitoring and the system to just work")
and the needs list given with it. FMON-AREQ8 and 10 to 21 are the operator's
statements of 2026-11-04, numbered in the order the spec states them. FMON-AREQ4 and
7 are **author proposals** the operator has not stated; they are here so the
operator can confirm or strike them.

### FMON-AREQ1: Monitoring just works `[status:proposed]`

A session that has launched other sessions learns when any of them needs
something, with no configuration beyond a documented one-line command, the same
for every supported agent harness that can run a command. Where the active proxy
injects the call, it may pass explicit and non-standard parameters; the default
form serves agents that learned the command from the skill files.

### FMON-AREQ2: Many sessions at once `[status:proposed]`

A reader can follow everything it launched, or select by executor or status,
across the fleet through the hub or on the local executor only.

### FMON-AREQ3: Every need that stops a session is an event `[status:proposed]`

A session waiting for input (question, approval, menu), stopped on a
provider/proxy/account error (including a usage-limit menu), ended its turn and
waiting, exited or crashed, stalled, with dead sub-agents or background runs, and
an executor-level problem each reach the reader with a reason it can act on.

### FMON-AREQ4: At-least-once, deduplicated, never silent (author proposal) `[status:proposed]`

Across reader, daemon, hub and network failures a reader loses no event, a repeat
is recognizable as a repeat, and when completeness cannot be guaranteed the stream
says so in-band. An unreachable source never looks like a quiet fleet.

### FMON-AREQ5: What needs a reply is a state, not a history `[status:proposed]`

A reader that attaches, joins a session to its selection, or lost its place can
learn what needs something now without replaying history.

### FMON-AREQ6: An event leads to the session `[status:proposed]`

From an event, on any executor, the reader can show, read the logs of, prompt and
attach to the session by an id that means the same session everywhere. Answering a
modal menu is as robust as the software can make it (time-of-check/time-of-use
included): the software provides the safety machinery, so an agent need not supply
precise responses to avoid technical errors (operator, 2026-11-04).

### FMON-AREQ7: No reading of terminals by the reader (author proposal) `[status:proposed]`

Detecting a session's state does not require the reader to poll a multiplexer pane.

### FMON-AREQ8: Cheap to read (operator, 2026-11-04) `[status:proposed]`

Anything that lowers the number of tokens an agent consumes is an improvement. The
default output is the most token-efficient format, which is plain text. A line is
one self-contained event in a stable format. A reader is woken only by events that
change what it should do next; a burst of the same issue across sessions is
presented as one line.

### FMON-AREQ9: One CLI vocabulary `[status:proposed]`

Selection, ids, `--hub`, `--since` and `--json` mean the same in
`ah agent notifications`, `ah session` and `ah inbox`; no flag lacks a stated purpose. (`--hub`
is the spelling once FOBS-AREQ16 lands; until then the three commands spell it
`--server` and agree with one another.)
The words _executor_ and _hub_ are used consistently in the spec and in every
UX surface; _host_ is not a term of this spec (operator, 2026-11-04). _Hub_ is the
operator's later decision of the same day for the central side that this requirement
first called a server ([Fleet-Observability.md](Fleet-Observability.md)
FOBS-AREQ16, with `ah session` becoming `ah sessions` under FOBS-AREQ6; § Vocabulary,
Names).

### FMON-AREQ10: Mechanically tracked properties only (operator, 2026-11-04) `[status:proposed]`

Selection and ownership use properties the substrate tracks itself, such as who
launched a session and where it runs. Agent-contributed properties are not free
(they cost context) and are error-prone, so no agent is asked to name, tag or
label anything for monitoring to work.

### FMON-AREQ11: Everything goes to the hub; the topology is a star (operator, 2026-11-04) `[status:proposed]`

Every event and attention state is relayed to the hub. Federated hubs are
star-shaped: connections are established toward the central hub to establish
presence, and information flows in both directions over them.

### FMON-AREQ12: Visibility follows access to the session's resources (operator, 2026-11-04) `[status:proposed]`

A reader sees a session only when it can access **all** of the session's resources
(its repositories and the other sensitive resources defined in
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md)). In the open-source hub the
access rules are the administrator's organization configuration, on top of team
membership; deriving them from a VCS forge is commercial-platform work and not part
of this open spec. The spec defines the decision seam and extends the existing
team and org-role model (§ Session visibility).

### FMON-AREQ13: One combined stream, or focused streams (operator, 2026-11-04) `[status:proposed]`

The same command can deliver event streams focused on different things, and a
combined stream so an integration launches a single `ah agent notifications` instead of
several.

### FMON-AREQ14: A session can be marked complete (operator, 2026-11-04) `[status:proposed]`

There is a way to mark a session complete, so its resources can be cleaned up.
(The precise semantics are an author proposal, D3.)

### FMON-AREQ15: No separate retention (operator, 2026-11-04) `[status:proposed]`

The monitor's results are not retained as a store of their own, and the monitor has
no retention setting. The stream derives from data Agent Harbor already retains
(per-session queues, AHR files, manager journals). Read honestly, that includes one
thing the hub must hold for `--since` replay to work across executors: the events
the executors relayed to it, as the hub's copy of the session's retained history.
Its lifetime is that of the session's retained history on the hub, not a figure of
this spec (§ Resumption, No retention of its own; D17).

### FMON-AREQ16: Sessions without resources are visible unless incognito (operator, 2026-11-04) `[status:proposed]`

A session that accesses no resources is visible to every reader the hub's rules
admit to the workspace, unless it is marked **incognito**. An incognito session is
visible only to its launcher and to those who may drive it (the one definition is the
_incognito audience_ of § Vocabulary, which reads "launcher" as the launcher chain).

### FMON-AREQ17: An ended session is not gone (operator, 2026-11-04) `[status:proposed]`

A session that ended with `outcome: done` can still be resurrected. It is cleared
from the standard UX views after a while, its resources may be cleaned up after some
additional delay, and its AHR recordings persist even longer. The delays and their
names are author proposals (D3).

### FMON-AREQ18: A launcher sees what it launched (operator, 2026-11-04) `[status:proposed]`

A reader always sees the sessions it launched, directly or transitively, whatever
their resource set (§ Session visibility, the launcher exception).

### FMON-AREQ19: The user controls whether agents may complete (operator, 2026-11-04) `[status:proposed]`

The user controls whether **agents** may complete sessions, by a setting that applies
to calls made from inside a session (a capability-token or `AH_SESSION_ID` caller)
and not to a human user. The default is launcher-chain only, which the operator approved (§ Completing a session).

### FMON-AREQ20: Completion is a privilege in team workspaces (operator, 2026-11-04) `[status:proposed]`

In a team workspace not every user may mark sessions complete. Completion is its own
request category, separate from driving a session, granted through the existing team
and org-role model ([Organizational-Context.md](Organizational-Context.md) request
categories, [Organizations-and-Teams.md](Organizations-and-Teams.md) team roles). The
category is `session.complete` (operator-approved name).

### FMON-AREQ21: Extend the team access model, do not invent one (operator, 2026-11-04) `[status:proposed]`

Access control extends the existing team ACL specs: team membership gate, org-role
request-category grants scoped by `projects`, and the consent boundary for agents.

## Design

### Vocabulary

| Term                      | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **launcher**              | The session that started another (`launched_by`), recorded mechanically. "Mine" is: sessions I launched, transitively.                                                                                                                                                                                                                                                                                                                                                                                                             |
| **executor**              | The machine-side daemon and runtime a session runs on, as in [Executor-Enrollment.md](Executor-Enrollment.md). Sessions record the executor they run on.                                                                                                                                                                                                                                                                                                                                                                           |
| **selector**              | The shared flag set that picks sessions (§ The selector flags).                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| **attention**             | The per-session state the substrate derives (§ Attention).                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| **focus**                 | A group of event kinds a stream can be narrowed to (§ Focus).                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| **feed**                  | A hub's ordered log of the events it admitted, with a `feed_id` and a `seq` assigned in commit order; the local daemon serves one for its own sessions as an index over the queues it already holds. The hub's log is its copy of the session's retained history, with no lifetime of its own (§ Resumption, D17).                                                                                                                                                                                                                 |
| **monitor**               | One running `ah agent notifications` process. Monitors are independent: any number may watch one scope, each receiving every event that matches its own scope, with no stored position.                                                                                                                                                                                                                                                                                                                                            |
| **epoch**                 | A session's registration generation, **held by its origin** (the registering daemon) and only floored by the hub: `max(its own last epoch, the highest the hub has accepted for the session + 1)` for a new registrant; the current registrant's routine re-registration keeps its epoch. A session moved to another executor starts a new epoch, so its event ids restart safely; a restart on the same executor continues the epoch. Question and option ids carry the epoch and so never repeat (§ Events, § Acting on events). |
| **continuation**          | A new session, with its own id, registered as `continuesFrom` an ended one by `ah session resume --agent` ([CLI/session.md](CLI/session.md#ah-session-resume)). It has its own attention and epoch (§ Membership, § After a session ends).                                                                                                                                                                                                                                                                                         |
| **incognito audience**    | The one definition used everywhere: the **launcher chain** of an incognito session (the session that launched it and, transitively, those that launched that one, each expanded along `continuesFrom`) **and** anyone who may drive it (Drive: `task.steer` for the session's project). A person at a terminal, a reader outside any session, is also in it when they are the launching user. A session-bound reader, a monitor inside a session, is not: it is in the audience only through its own launcher chain or by driving. |
| **reader chain**          | The sessions a monitor inside session R stands for: R, the sessions R continues when the step is allowed, and the retired sessions R succeeds after a rolling restart (§ Membership).                                                                                                                                                                                                                                                                                                                                              |
| **visibility generation** | A hub counter per team (per user for personal sessions, per organization for rule changes) that increases only when a change flips what, or which sessions, at least one member of that scope has in view: a visibility decision flipping, or a chain or alias change moving an existing session into or out of a reader's selection. The cursor carries a hash of the generation the monitor has _applied_, not their sum (§ Events, Cursor).                                                                                     |

**Names.** Two operator decisions of 2026-11-04 in
[Fleet-Observability.md](Fleet-Observability.md) change names this spec uses:
FOBS-AREQ6 renames the command group `ah session` to `ah sessions` (the singular is
removed), and FOBS-AREQ16 calls the central side a **hub** in every command, option
and setting, with `--hub <NAME>` replacing `--server`. [CLI/session.md](CLI/session.md)
states the first at its head and keeps `ah session <subcommand>` in its body until the
rename lands, and this spec follows it: commands are written as that spec writes them
(`ah session list`) and read as `ah sessions list` once the rename lands, the central
side is a hub, and the option is `--hub`. Quotations of
[Auto-Daemonization.md](Auto-Daemonization.md) keep that spec's word "server". The
rest of the rename is not this spec's to make. The `follow_up` commands that lines
carry come from **one command-name constant** in the implementation (today
`ah session`, `ah sessions` once FOBS-AREQ6 lands), so the rename changes the golden
lines in one place and no line hard-codes the group name.

### Membership

Session S is _mine_ when I launched S, directly or through sessions I launched.
The launcher chain may pass through sessions the reader cannot see (§ Session
visibility): membership is computed on the full chain, and only the visible
members are delivered.

**Who "I" is.** A monitor inside session R stands for R's **reader chain**: R, the
sessions R continues (its `continuesFrom` chain upward, newest to oldest) and, when R
is recorded as the **successor** of retired sessions by a rolling restart (below),
those retired sessions. (A reader outside any session that names an alias, such as
`--launched-by @fleet-manager`, stands for whatever that alias resolves to, expanded
the same way.) A session is _mine_ when its launcher chain reaches any member
of that chain. A manager that hit a limit and was brought back with
`ah session resume --agent` (a new id) therefore keeps the workers its predecessor
launched, with no alias re-pointing. This is the commonest resume, and without the
upward walk its monitor would see none of its fleet.

**Every step needs the same principal (author proposal, D1).** The step from a
continuation C to the session P it continues is taken only when C's `resumed_by` is
the principal P ran as (the user P was launched under). The step from a replacement
to the retired session it **succeeds** (below) is taken only when the successor was
recorded by the principal the retired session ran as, or by a holder of
`task.steer` on the retired session who is that same principal: a successor record
made by anyone else is ignored for the chain. Without that condition the
step is an escalation: anyone who may drive a manager can resume it with `--agent`,
and its continuation would then inherit, through the chain, the launcher exception
over every worker the manager launched, workers that Rule 1 hides from the person who
resumed it. When the principals differ the chain stops at C: the continuation is
still _mine_ downward where its own `launched_by` says so (§ Continuations), and for
everything else the reader follows Rule 1 like any other reader. The same condition
applies to every use of the chain (the selector, the default scope, the launcher
exception and the incognito audience). The chain is walked at the hub and by the
local daemon from recorded relations only, is bounded to 32 links (author proposal,
D3), and ends at a session it has already visited, so a cycle cannot loop. The
launcher exception (§ Session visibility) uses the same chain.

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

**Rolling restart (assumption).** The reader chain above generalises this case. A
manager that re-points its alias to a replacement session ([Manager-Agent.md](Manager-Agent.md) FM-AREQ24) keeps the
sessions the previous session launched only if the replacement is recorded as the
**successor** of the retired session and the selector expands an alias to the whole
successor chain. FM-AREQ24 re-points the alias and retires the old session; it does
not record a successor, so this is a pending amendment to that requirement. Without
it, sessions launched by the retired manager are not "mine" of the replacement.
**Who may record a successor** (author proposal, D1): the principal the retired
session ran as, acting from a session or terminal that holds `task.steer` on it; a
record by anyone else is stored but ignored by the chain (above). Recording a
successor, like re-pointing an alias, changes which existing sessions a reader's
scope covers, so it **bumps the visibility generation** of the scope of the sessions
it moves (§ Events, Cursor), and a stateless re-arm with an older cursor then
reconciles instead of missing the workers that joined the selection.

**Continuations.** `ah session resume --agent` registers a _continuation_: a new
session with a fresh id whose `continuesFrom` is the ended session (CLI/session.md
§ ah session resume, which also says the agent resumes in the original's working
directory). Author proposal (D3): the continuation's `launched_by` is **copied from
the original's**, so the launcher chain continues unbroken and a human who resumes a
worker does not take it from its manager; who ran the resume is recorded separately as
`resumed_by`. **The copy, and everything downstream of it, holds only when
`resumed_by` is the principal the original ran as.** When someone else (a driver V
who is not the original's principal U) resumes the worker, the continuation is
registered with **no launcher** (its `continuesFrom` is recorded), so it is not
"mine" of U's manager through the launcher chain or through `continuesFrom` below, and
V's session does not become visible to U's fleet by that route; it is visible to
whoever Rules 1 and 2 admit, as any session. The continuation inherits the original's `incognito` flag (it can only
be narrowed further, never widened) and **starts with the original's resource set**
(its own exposures add to it), so it is visible to exactly the readers the original
was. A session is also _mine_ when its `continuesFrom` chain reaches a session that is
mine, each link taken only under the same-principal condition above. An in-place resume of a paused or dormant session (no `--agent`) is the same
session and changes none of this. Copying `launched_by` and recording `resumed_by` are
pending amendments to the registration (§ Dependencies).

Membership has one definition, used by the selector, the default scope and the
snapshot. Monitors are independent, so a session visible to two monitors (a manager
and its parent) is delivered to each.

Serves: FMON-AREQ1, FMON-AREQ2, FMON-AREQ10.

### The selector flags

One table, identical on `ah session list`, `ah inbox list|watch` and
`ah agent notifications`:

| Flag                        | Selects                                                                                                                            | Purpose                                              |
| --------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| `--launched-by <ALIAS\|ID>` | sessions that session launched, directly or transitively (proposed in the inbox and session CLI specs)                             | everything a manager launched                        |
| `--executor <NAME\|ID>`     | sessions running on the executor (globs on names; repeatable, OR). Extends `ah session attach --executor <ID>`, which takes one id | an executor problem, an executor going down          |
| `--status <STATUS>`         | lifecycle status as `ah session list --status`, **at the time of the event**, so `ended` events of formerly running sessions pass  | drop ended sessions from a list; follow running ones |

`ah agent notifications` also takes `--session <ID>` (below). Different flags combine
with AND. Membership is live.

**`--launched-by` follows continuations downward** (author proposal, D3).
`--launched-by X` also matches the sessions launched by any continuation of X (a
session that `continuesFrom` X, transitively, each link under the same-principal
condition of § Membership), because a continuation takes over its original's workers
and goes on launching: naming the manager's old id after it was
brought back with `resume --agent` still selects its whole fleet. The walk is bounded
to the same 32 links and is cycle-safe. `ah session list` alone also has `--actionable`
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
    "id": "q1.7",
    "kind": "choice",
    "options": [
      { "id": "a1.1", "label": "Yes" },
      { "id": "a1.2", "label": "No" },
      { "id": "a1.3", "label": "Skip" }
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
    "id": "q1.9",
    "kind": "choice",
    "options": [
      { "id": "a1.5", "label": "Wait for reset" },
      { "id": "a1.6", "label": "Switch account" }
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
| `unknown`  | Its source is unreachable                       | `source_unreachable`, `deregistered`                                                                           | hub                          |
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

`reason` `cleared` is **not** an ending: it appears only on the `AH~` retraction that
the view-clearing delay sends for an abnormal ending (§ After a session ends), whose
`what` is `ended/cleared`. The word _completed_ in this table is the agent's ending
(`reason: completed`, the agent finished its work); the user's mark made by
`ah session complete` is called **marked complete** everywhere, and its event is
`session.marked_complete`, so the two never read alike.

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
labels (author proposal, D2). **Where labels live.** Labels exist only in the
question record on the executor and in the restricted `question.labels` of the
attention level the hub keeps. No queue entry (own queue, parent queue, attention
journal), outbox row or feed-log entry carries a label or the question's text: those
copies hold the question id, the kind and the option ids. Labels are attached at
delivery, by the hub for the hub feed and by the local daemon for the local feed,
**after** the Drive check, so the own-queue copy that reaches a launcher without a
Drive check cannot leak them, and a replayed past event shows ids without labels once
its question instance has closed. The JSON of this section is the delivered form for a
reader who holds Drive.

**Who sees agent-written text** (author proposal, D2). The reason for withholding
labels applies to every piece of text the agent or its screen produced, not only to
labels: a `trust: external` summary (the agent's own words, for example the last
lines of a report) and a Manager Journal entry's summary (the Manager's prose, which
quotes workers) can hold file contents, commands or secrets just as a menu label can.
They are delivered in full only to readers who hold Drive for the session's project.
An observe-only reader gets the substrate's fixed template for the kind (for example
`waiting on a menu with 3 options`) or, where the kind has none, `(text withheld)`,
and its line carries no `[external]` marker, because no external text is in it. The
substrate-templated parts of a line carry no agent text and go to every reader who
may see the session. As for labels, external text lives only in the executor's own
record and in the restricted level the hub keeps; queue, journal, outbox and feed-log
copies hold the template, and the delivering side attaches the external text after
the Drive check. A reader who sees a session only through the launcher exception is
gated like any other reader: the exception grants visibility, not Drive.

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
ends). A second carve-out: `unknown/deregistered` (its executor shut down cleanly,
so the session's state is not known, which raises no alarm) is **not** actionable,
unlike `unknown/source_unreachable`. An ended session is not gone: it stays resumable. A state otherwise stops
being actionable when its condition clears. A reader that wants the finished sessions
too asks `ah session list --status ended`.
`attention` appears as `activity.attention` in the session wire object on every
hub and daemon, so `ah session list|show --json` agree with the stream; `awaiting_input`
stays and equals `state == input`.

Serves: FMON-AREQ3, FMON-AREQ5.

### Detectors

Admission is by detector (§ "Keeping the bar high" of the channel spec). Honest
status of each:

| Kind                                                                                                        | Attention                                  | Detected by                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | Status     |
| ----------------------------------------------------------------------------------------------------------- | ------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| `session.awaiting_input`                                                                                    | `input`                                    | an inbox item entering; hook-sourced when the agent has a hook, else a screen recognizer, labelled heuristic in `awaiting_input_source`                                                                                                                                                                                                                                                                                                                                                                                                        | ☐          |
| `session.provider_blocked`                                                                                  | `provider`                                 | the Active Proxy classifying upstream responses (401/403, 429 with a limit body and its reset time, 5xx/overload) and the recognizer registry for what the proxy cannot see (proxy tunnel failure banner, usage-limit menu, login screen)                                                                                                                                                                                                                                                                                                      | ☐          |
| `session.idle`                                                                                              | `idle`                                     | the inbox item for an ended turn entering ([Inbox-Prioritization.md](Inbox-Prioritization.md): "ended turn awaiting the user"); `done_reported` when the report states `outcome: done`. No timer of its own                                                                                                                                                                                                                                                                                                                                    | ☐          |
| `session.finished`                                                                                          | `ended`                                    | terminal state; gains `outcome`, `abnormal`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | ✓ (extend) |
| `session.lost`                                                                                              | `ended/lost`                               | reconciliation ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §4) finding the agent process gone with no recorded exit                                                                                                                                                                                                                                                                                                                                                                                                          | ☐          |
| `session.children_lost`                                                                                     | `degraded`                                 | a child session or background run reaching failed/vanished while its parent runs (`ah session tree --observed`, `ah agent list-background`)                                                                                                                                                                                                                                                                                                                                                                                                    | ☐          |
| `stall.concluded`, `thinking.stall`, `loop.detected`                                                        | `stalled`                                  | existing detectors                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | ✓          |
| `safety.prompt.parked`                                                                                      | `input/approval`                           | existing recognizer                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | ✓          |
| `process.timeout`                                                                                           | `stalled/command`                          | existing                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | ✓          |
| `session.slow`, `issue.confirmed`, `manager.corrected`, `workflow.milestone_landed`, other registered kinds | none                                       | existing; delivered unchanged on the own queue, and on the fleet stream only with the `info` focus                                                                                                                                                                                                                                                                                                                                                                                                                                             | ✓          |
| `session.marked_complete`                                                                                   | none                                       | `ah session complete`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | ☐          |
| `session.resumed`                                                                                           | none (attention returns to its live level) | the existing lifecycle event `SessionResumed` ([Session-Lifecycle.md](Session-Lifecycle.md): a Dormant session left Dormant, in place, same id), already mirrored in the workspace feed ([Workspace-Feed.md](Workspace-Feed.md)); reused deliberately and not renamed                                                                                                                                                                                                                                                                          | ✓ (relay)  |
| `session.continued`                                                                                         | the continuation's own level               | the registration of a continuation of an ended session (`continuesFrom`, new id), written once to the continuation's attention journal with `continues_from`                                                                                                                                                                                                                                                                                                                                                                                   | ☐          |
| `session.hidden`                                                                                            | none                                       | synthesized **per reader** by the delivering side (the hub for the hub feed, the local daemon for the local feed) when the visibility decision stops admitting a session that reader was shown (§ Session visibility); **never stored** in any queue, journal or feed log                                                                                                                                                                                                                                                                      | ☐          |
| `executor.problem`                                                                                          | `executor`                                 | daemon self-checks: free space of volumes sessions use below `disk_low`; a daemon restart that orphaned sessions; the process that hosts a session's terminal gone (not a multiplexer probe: the daemon supervises that process)                                                                                                                                                                                                                                                                                                               | ☐          |
| `executor.unreachable`, `executor.recovered`                                                                | `unknown`                                  | the **hub**, when an executor goes silent without a clean deregistration (a dead daemon cannot report its own death): for an enrolled executor the transition of its presence state into or out of `degraded` (Executor-Enrollment.md § 6.7.1) ([Fleet-Observability.md](Fleet-Observability.md) FOBS-AREQ11); for a direct daemon the loss and return of its reverse stream with a "last heard" older than the threshold (FOBS-AREQ10). One notion of an executor being gone; the threshold is FOBS-AREQ11's count of missed heartbeats (D16) | ☐          |

Recognizers are fixture-tested per agent and version; they key on structure, not
on text that may be a suggested prompt, and a recognizer that cannot decide yields
no event rather than a wrong one. Kinds above marked ☐ are requested for classes 1
and 2 and registered only with their detector.

Control lines are not session events and ignore the selector, but **never the
visibility decision**: `feed.snapshot` begin/end, `attention.snapshot`, `feed.gap`
(events may have been lost; a snapshot follows), `source.degraded {hub, since}`
and its recovery `source.recovered`, and `reconcile` (the reader's model of its sessions is stale, § Resumption). A `feed.gap` is computed per reader and names no session: the
hub never forwards a per-session gap (for example an origin's outbox overflow) to a
reader that fails the visibility decision for that session, and to a reader that
passes it the gap says only that a snapshot follows. `source.degraded` names the
hub, never a session. Whenever scope is narrowed instead of failing, the stream
says so with `scope.narrowed` (§ The command, Sandbox). In the line format
`feed.snapshot` begin and end have no line of their own (the attach output of
§ Snapshot stands for them and its `snapshot` line closes it), and an
`attention.snapshot` is printed as a `[snapshot]` entry on attach or as an `[entered]`
event line mid-stream (§ Line format); the JSON format carries all of them as control
objects.

### Events

The channel spec's event ([§ Event shape](Agent-Notification-Channel.md#event-shape))
plus the fields a many-session reader needs. Additive: a single-session reader
ignores them; hook and drain-endpoint shapes are unchanged.

```json
{
  "cursor": "c1.L9d1:00000008f3a2-7b21.a3c:5c0e9a41b7d2-3f9a~4be10c3a",
  "eid": "5b1f0c7a9d3e4f21",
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
    "hub": "main",
    "launched_by": "ses_01JD8A4CQ7M2X9V5N3T6H8KBWE"
  },
  "attention": {
    "state": "input",
    "reason": "menu",
    "question": {
      "id": "q1.7",
      "kind": "choice",
      "options": [
        { "id": "a1.1", "label": "Yes" },
        { "id": "a1.2", "label": "No" },
        { "id": "a1.3", "label": "Skip" }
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
otherwise it is omitted (§ Session visibility). The same holds for `queue`, `epoch`
and `id`: when `queue` names a session the reader may not see (the event is
delivered to a launcher's queue and the reader sees the worker but not that
launcher), these three fields are omitted and the reader gets the event's random `eid` alone (below),
because the queue id names the hidden session and `id` is its event count.

- **Subject and queue.** `session` is the **subject** (the session the event is
  about). `queue` is the id sequence the event was written to: a subject's own
  queue, its parent's queue (today's `session.finished`, `session.awaiting_input`,
  which the channel spec publishes to the launcher), or the subject's
  **attention journal**, a separate per-session id sequence for the kinds this spec
  adds. `id` is the position in `queue`.
- **Where new kinds go.** The new kinds (`session.idle`, `session.provider_blocked`,
  `session.children_lost`, `session.lost`, `session.marked_complete`, `session.continued`,
  `executor.*`) are written to the attention journal and the feed **only**: never
  to the subject's own queue, hook or proxy note, so a worker is not woken by its
  own state. Existing kinds keep their recipients and are additionally relayed to
  the feed.
- **Identity.** An event's position key is `queue` + `epoch` + `id`, **assigned once, by
  the origin, at the moment the event is written**, and the same key rides on every path
  the event takes. At the same moment the origin stamps the event with an **`eid`**, a
  random 64-bit value (16 hex characters) that also rides on every path and is the
  cross-path dedup key. `cursor` is opaque. A same-executor child's `session.finished` is
  written to its launcher's queue (today's recipient rule), is relayed to the feed
  under that same key, and so reaches a manager once, whether through the own-queue
  part or the fleet part of its monitor. When the recipient's queue lives on another
  executor, the origin cannot write into it (a queue lives in one executor's
  database), so the event is written to the **subject's attention journal** and
  relayed under that key; there is no second, parent-queue copy and so no second key.
  **A queue the reader may not see.** For a reader who may not see the queue's owning
  session, the delivering side (the hub, or the local daemon) omits `queue`, `epoch` and
  `id` and delivers the `eid` alone: the queue id names the hidden session and `id` is
  its event count. The `eid` is random, so it needs no key (a daemon that has never
  connected delivers it too), names no session and carries no count. It is the same for
  every reader and every path, which the dedup relies on; two readers who collude learn
  only that they were shown the same event, which they could tell each other directly
  (author proposal, D18(d)). It stands in for a hidden queue wherever a queue id would
  otherwise appear (the multi-hub `eid` set below).
- **Epoch and who may register.** **Held by the origin** (the registering daemon) and
  floored by the hub, never assigned by it. The **registrant** is the pair of the device
  and the daemon instance (an identity the daemon persists in its database, so a restart
  of the same daemon is the same registrant, and a second daemon on one device is
  another). Only a _new_ registrant starts a new epoch: it takes `max(its own last epoch
for the session, the highest the hub has accepted for the session + 1)` and sends it
  with the registration. **A routine re-registration by the current registrant**
  (every reconnect, and a terminal-status register: Auto-Daemonization makes
  registration idempotent) **presents its current epoch and is accepted unchanged**, so a
  hub blip never bumps the epoch and never invalidates an open question or option id. The
  hub **rejects a registration whose epoch is below the highest it has accepted** (a
  current registrant that was behind, for instance after its database was restored, is
  given the floor once and succeeds on retry). A daemon never starts an epoch on its own:
  while the hub is unreachable, a restart of the daemon or of the session's agent
  process **continues the current epoch** and the persisted id sequences and counters of
  the session record (a restart does not wipe the session record), so no event key and no
  question or option id is reissued, and the next registration with the hub presents the
  same epoch. A daemon whose _database was recreated_ holds none of the old sessions: it
  relays nothing for them until the hub gives it a floor, and with no hub configured no
  other registrant can exist. A restart that took `own epoch + 1` on its own could
  collide with the number the hub later gives another executor for the same session
  (author proposal, D7).
  **Which daemon may register an existing session id** (author proposal, D7). Only (a)
  the **current registrant**, and (b) a **different executor by an authenticated move**:
  the executor migration of
  [Session-Leadership-Migration.md](Session-Leadership-Migration.md), requested by the
  principal the session runs as, in which the hub **supersedes** the old registrant (it
  records the old registrant as superseded from that epoch on). That spec does not say
  this today (it flushes the AHR recording and keeps the session id, and its word "fence" is the filesystem
  snapshot fence), so the move is an amendment of it, made 2026-11-05 (§ Dependencies), and was not
  an existing mechanism before it. Any other daemon's
  registration of an existing id is rejected as `session_exists`, with no floor and no
  detail, so a daemon that has merely seen a session id cannot take the session over.
  A **superseded registrant** is told on its connection (`superseded`, with the epoch
  that replaced it), or at its next connection if it was unreachable at the move; it
  stops accepting new events for the session and relays what it still holds, and it
  never retries a registration. The hub keeps accepting the **old epochs' unsent
  events** from the registrant that held each epoch, for as long as the hub keeps the
  session, with no time limit: they are keyed by the old epoch and cannot collide with
  the new registrant's. A drained event arrives `late: true` and, because the registrant
  was superseded, it is **informational**: it never makes a session actionable (its
  attention upserts lose to the new registrant's level by `(epoch, version)`), and an
  executor that comes back after a long outage loses nothing. This is the one exception to the registrar-only
  rule (§ Architecture, step 3). A session's epoch only increases. Question and option
  ids carry the epoch (§ Acting on events). Attention upserts carry `(epoch, version)`
  and the hub keeps the greatest by epoch, then version.
- **Dedup.** A repeat can arise in three places, and each has one place that removes
  it (author proposal, D18).
  1. **A resend by the origin** (the acknowledgement was lost): the **hub dedups at
     ingest.** The origin's outbox sends each queue's events in `(queue, epoch, id)`
     order, the hub keeps `accepted_through` per `(queue, epoch)` (one integer per queue,
     next to the latest attention per session it already keeps), and a resend at or
     below it is dropped and acknowledged again. `accepted_through` is persisted and
     advanced in the **same transaction** that appends the event and upserts the
     attention level that rode in its outbox row. A drained outbox event is therefore
     accepted once, takes the next feed position and is delivered `late: true`; it is
     never "below a watermark", because no watermark exists. The first event of a
     `(queue, epoch)` at a hub sets its base (a session newly routed to a hub starts there
     with its current level). **An id above `accepted_through + 1`** with no gap marker
     before it (a row lost, a hub that missed rows) is accepted, and the hub appends a gap
     marker for that queue, which readers of the session get as `feed.gap`. On an outbox
     overflow the origin relays a `feed.gap` and the hub moves `accepted_through` past the
     dropped ids with it. A superseded registrant's drain uses its old epochs' own
     sequences.
  2. **The local feed and the hub feed** are disjoint by construction: the hub's copy of
     the reader's own origin is excluded (§ Architecture, step 4), and the default
     scope's own-queue part is served by the same local feed, so an event that matches
     both the own-queue part and the fleet part of one monitor is one event of one feed,
     evaluated once against the union of the selections. No dedup state is kept for it.
  3. **A session routed to more than one hub** ([Session-Routing.md](Session-Routing.md))
     reaches a reader that reads two or more hub feeds once through each, under the same
     `eid`. Only here does the reader's daemon keep a dedup state, and only while
     that monitor reads two or more hub feeds: a plain **set of `eid`s**, bounded to 10 000
     keys, each dropped after `dedup_horizon` (default 1
     hour). There are no prefixes, no per-queue state and no watermarks, so a hidden
     queue is named nowhere. Past the bound the reader gets `feed.gap` and a snapshot
     (announced, FMON-AREQ4 permits it); a duplicate that outlives the horizon prints
     again, and the two prints carry the same session, kind and `ts`, which makes the
     repeat recognizable, though not by `c=` (the two hubs' cursors differ). A monitor
     of one hub plus the local feed holds no set at all.
     A late event with a lower id than one already delivered cannot arrive from one origin
     (its outbox drains in order); across queues and sources there is no order to violate
     (below). What a restarted monitor loses is only what it did not print: it recovers by
     state or by `--since <cursor>`.
- **Executor events.** `executor.*` events are about no session. They are written to an
  **executor journal**, a queue like any other with its own `epoch`, `id` and
  `accepted_through`, one per `(executor, source)` where the source is `daemon` (for
  `executor.problem`, assigned by the executor's daemon, which resends it like any
  event) or `hub` (for `executor.unreachable` and `executor.recovered`, assigned by the
  hub and never resent). The two sources therefore have two namespaces and cannot
  collide, and a resent `executor.problem` is dropped at the hub like any resend. The
  schema is `{kind, executor, affects: {count, ids}}` plus the `eid` every event carries;
  the journal's `id` counts the executor's events and so would tell anyone who sees one
  session there how busy the executor is, so **it is shown to no reader**: a reader gets
  the `eid`, and positions only inside the permuted cursor. They pass the visibility
  decision like any event: `affects` is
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
  table exists to bound or persist). It has one entry per **feed** the monitor reads
  and one visibility marker: `c1.<entry>[.<entry>]...~<g>`, for example
  `c1.L9d1:00000008f3a2-7b21.a3c:5c0e9a41b7d2-3f9a~4be10c3a`. It uses only
  `[A-Za-z0-9._:~-]`, is lower-case hexadecimal wherever it is hexadecimal, and is
  printed on every event line (`c=`) so a caller can resume from it and recognise a
  repeat.
  - **`L<tag>:<pos>-<chk>` is the local feed.** `<tag>` is the first three hex characters
    of a hash of the local feed's id (an identity the daemon generates when it
    creates its database), `<pos>` is a 12-hex-character position in the local
    daemon's index, in arrival order, of
    every event written to a queue or journal on this executor, and `<chk>` is the
    4-hex check value (below). The tag gives the
    local feed an identity: a cursor taken on another executor, or before a daemon
    database was wiped and recreated, carries another tag and so yields `feed.gap`
    and a snapshot, instead of being read as a position of this feed (a foreign
    position can sit before, inside or beyond the new index, and would skip events
    or wait for ones that never come). The local feed serves **one principal**, the user
    the daemon runs as. The default scope's
    **own-queue part is served by it too** (the own queue's events have local-feed
    positions like any other), so the cursor has no separate own-queue entry and a
    same-executor child's `session.finished` has exactly one source and one position
    (the hub's copy of the reader's own origin is excluded, § Architecture, step 4).
  - **`<tag>:<pos>-<chk>` is a hub feed.** `<tag>` is the first three hex
    characters of a hash of the feed's `feed_id`; `<pos>` is 12 hex characters and
    `<chk>` 4; a trailing `_` marks a `before` token (below). The hub numbers all its executors' events in one `seq`. A tag is a hint,
    not an identity: two feeds can share one (about 1 in 4 000 for a pair), so entries
    are matched in the **stable feed order** (the configured default hub first, then
    by name), and the check value below decides which feed an entry belongs to; an
    entry that verifies under neither feed is a `feed.gap` for the feed it was matched to.
  - **Positions are assigned in commit order** (author proposal, D10). A feed has one
    writer (the hub's append, the local daemon's index) that assigns the next
    position inside the transaction that makes the event durable, and a tailing
    reader is served only up to the **committed watermark** of the feed (the highest
    position below which everything has committed), so a cursor
    can never pass a lower position that has not yet committed and "everything at or
    below the cursor was delivered" holds on any store, a non-SQLite hub store
    included.
  - **What a cursor promises.** For each feed the entry is a position such that every
    event of that feed at or below it that this monitor would deliver has been printed
    or is withheld by the monitor's filters. Events held in the fold buffer
    (§ Cost control) are not yet printed, so **a line's entry never passes the oldest
    held event of that feed**: it is the smaller of the line's own position and the
    position before the oldest held one. For a hub feed the daemon cannot compute
    "the position before" (it holds no key, and a permuted position has no
    arithmetic), so **every hub event arrives with two opaque strings, its `pos` and a
    `before`**: the `before` is the permuted position of the feed position immediately
    preceding it, **minted under its own label (`fmon/bef`)**, not the `pos` permutation, so
    that `before(E2)` never equals `pos(E1)` and a reader cannot chain adjacent events and
    estimate the rate of events it cannot see (test 68). The entry is the event's `pos`, or
    the `before` of the oldest held event, which is written with a trailing `_` so the
    hub knows which label to verify it under. A hub resuming from a cursor accepts either
    kind and continues after the event it names. (The local
    feed's positions are plain, and the daemon computes the same without help.) A
    monitor that crashes inside a fold window
    and resumes from the last cursor it printed therefore replays the held events
    instead of skipping them; it may also repeat a line already printed, which its
    `c=` makes recognizable. Resume never skips; it may repeat.
  - **Keys: one master per feed, one label per purpose** (author proposal, D10 and D18). A feed (a hub, or a local daemon for the
    local feed) holds one master key, persisted with its database. Every use is an
    HMAC-SHA-256 of that key over a fixed **domain label** followed by the fields, with
    a different label for each purpose: `fmon/pos` (the round function of the position
    permutation), `fmon/bef` (the round function of the `before` permutation, so no
    `before` token equals any `pos`), `fmon/chk` (the check value, over a `kind` so a
    check minted for a position is not valid for a `before` token), `fmon/gen` (the
    visibility hashed counters) and `fmon/tag` (the scope tags). There is no per-reader
    surrogate label: the random `eid` of an event needs no key (§ Events, Identity). A
    value minted for one purpose is never valid for another (a check value cannot be
    replayed as a hashed counter, a scope tag is not a counter), exactly as with separate
    keys. The reader's daemon also holds a key of its own, `cur`, persisted in its
    database, used with the label `fmon/cur` to fold the visibility hash. **Rotation:**
    one rotation of a feed's master keeps the previous master valid for one generation
    for `fmon/pos`, `fmon/bef` and `fmon/chk` (positions, `before` tokens and check
    values verify under either; one that verifies under neither yields `feed.gap` and a
    snapshot). It changes the hashed counters and the scope tags at once, so every
    monitor reconciles once, announced by `AH-CTL reconcile`, and no event repeats (an
    `eid` does not depend on any key). The purposes cannot be rotated independently;
    rotation is rare, and this is the cost of
    one key. Rotating the reader daemon's `cur` changes every `<g>` it minted: one
    reconcile. A daemon that loses its `cur` key (a wiped database) is in the same case
    as for a wiped local feed: its cursors yield `feed.gap`, and then `reconcile` is not
    printed as well (the gap's attach output already rebuilds the model).
  - **Hub positions are opaque** (author proposal, D10). `<pos>` is a keyed
    permutation of the hub's `seq` (a 48-bit Feistel network whose round function is
    the `fmon/pos` HMAC over the principal, the `feed_id` and the round), and `<chk>` is
    the first 16 bits of the `fmon/chk` HMAC over `(feed_id, seq, principal, kind)`, where
    `kind` is `pos` or `bef`. A plain global `seq` would give any
    reader the event rate of the whole hub, including events it cannot see (a volume
    side channel); two permuted positions of one principal reveal no rate. The events
    of an executor are numbered in the same `seq`; the executor journal's own `id`
    (§ Events, executor events) is shown to no reader. **The check
    value is an integrity check, not a security control** (a cursor carried by agents through text is the likeliest thing in the system to be
    mangled by a dropped or altered hex digit: with no check a damaged position decodes to some
    other position and the resume silently skips or repeats). It catches a damaged
    entry, and another principal's cursor, with probability 1 − 2^-16. Security does not
    rest on it: the permutation is keyed by principal, and replay is evaluated against
    visibility (§ Resumption), so a forged or foreign position can at worst move the
    forger's own resume point. The **local position is plain**, because a daemon's local
    feed serves one principal, its own user, whose sessions' event rate is theirs to
    know; it carries the same 16-bit check value, under the local daemon's own master
    key (the `fmon/chk` HMAC over `(local feed id, position)`), because a damaged local
    entry would resume at the wrong place just as silently.
  - **Bound, stated honestly.** At most the local feed and **three** hubs. The
    longest cursor is `c1.` (3) + local entry (22: `L`, tag, `:`, 12 hex, `-`, 4 hex check)
    - three hub entries (`.`, tag, `:`, position, `-`, check, and a trailing `_` when the
      entry holds a `before` token: 22 each, 23 with the marker) + `~` and 8 hex characters
      (9) = **103 characters** when all three hub entries are `before` tokens and **100**
      when none is, so it stays under 104. A user connected to **more than three hubs**
      does not get a failed attach: the default federated view reads the local feed and
      the first three hubs in a stable order (the configured default hub first, then by
      name), and says so in-band once per start with `scope.narrowed`, naming the hubs it
      does not read; `--hub <NAME>` reads exactly that one hub. A hub that appears while
      a monitor runs and would be a fourth is likewise named in a `scope.narrowed` line
      and not read (§ Resumption).
  - **`<g>` is the visibility generation the monitor has _applied_.** The hub keeps
    one counter per scope (per team, per user for personal sessions, per organization
    for rule changes). A counter increases **only when a change flips what, or which
    sessions, at least one member of that scope has in view**, in either direction (a
    gain or a loss). Two causes, one mechanism: (1) **a visibility flip**: a rule,
    role, grant or team-membership change that changes some member's decision for some
    session, a session's resource set growing or shrinking, or an incognito flip,
    that changes some member's decision; (2) **a selection flip**: a successor record
    or an alias re-point (§ Membership) that moves an existing session into or out of
    some reader's chain or alias expansion. It does **not** increase when a session
    or a continuation is registered, when a launcher is recorded, or when a resource
    set changes without changing any decision. A new registration needs no bump: events
    after a cursor are replayed under today's rules, and a session registered after the
    cursor has all its events after it. Bumping on every launch would do two harms. In a
    busy team `<g>` would have moved since almost every cursor, so every
    `--until-event --since` re-arm would print `reconcile` and the whole attach output.
    And a teammate's launch of an incognito session would move everyone's `<g>`,
    letting a reader count and time launches it must not see (the volume side channel
    the permuted positions close). The hub finds the flips by running the one
    visibility decision on the sessions a change touches, for the members of the scope
    it touches.
    - **A flip is an ordered marker, and `<g>` follows its consequences.** The hub
      appends a `visibility.flip` marker to the feed at the flip's place in the log. It
      names a scope by an opaque **scope tag** (8 hex characters of the `fmon/tag` HMAC
      of the scope id) and carries the scope's new **hashed counter** `hc` (the first
      32 bits of the `fmon/gen` HMAC over the scope and the counter): never a raw
      counter, never a session. The marker is sent to every principal who was **or is** a
      member of the scope across the change (old members and new members): a reader
      who is removed from a team gets the marker too, so its running monitor can print
      the `session.hidden` lines that the loss implies and does not keep a stale model
      until its next resume. A delivering side that reaches the marker computes its
      consequences for that reader from the new state: an `[entered]` line for each
      session that joined the reader's view with an actionable state, a `session.hidden`
      line for each that left it, each computed as a **difference against the monitor's
      shown-set** (§ Snapshot: the sessions this monitor has shown the reader and not
      since hidden), so a marker delivered twice (a reconnect, two monitors) changes
      nothing the second time. The reader's daemon keeps, per feed and scope tag, the
      last **applied** `hc`, the one whose consequence lines it has printed in full;
      a marker whose `hc` equals the applied one is ignored. Lines held in the fold
      buffer, such as `[entered]` events inside a burst, are not yet printed, so their
      marker's `hc` is not yet applied. A printed cursor can therefore never name a
      generation whose lines the monitor did not deliver. A monitor killed between the
      flip and its `[entered]` or `session.hidden` lines resumes from a cursor that
      still carries the old `<g>`, finds the current generation different, and
      reconciles (§ Resumption): the snapshot says what the lost lines would have said.
    - **`<g>` is a hash, built so that no one sees a counter.** The reader's daemon
      never holds a raw counter: it folds the applied `hc` values of the principal's
      scopes (per feed and scope tag, sorted) with the feed tags in the cursor and the
      **reader's session id** (empty for a person at a terminal) under its own `cur` key:
      `<g>` is the first 32 bits (8 hex characters) of that HMAC-SHA-256. On an attach
      with `--since`, the feed returns the principal's current `(scope tag, hc)` pairs
      (read atomically with the position, § Snapshot) and the daemon folds those the same
      way; equal means no flip since the cursor, different means a reconcile. `<g>` is
      compared for equality and nothing else, so it reveals no count and no distance
      between two values, and a principal that leaves one scope and joins another whose
      counter happens to be equal changes the set of pairs and so the hash (a sum would
      not). A hub added to or dropped from the feed set changes the set of tags hashed,
      so it is itself a change. **Binding to the reader:** because the session id is
      hashed in, a cursor taken by a terminal and used by a session-bound monitor of the
      same principal (or the reverse) never matches and always reconciles; reader chains
      differ, so nothing is replayed under the wrong chain. Two different states hash
      alike with probability 2^-32, which can make a reader miss one reconcile (author
      proposal, D14). The hub's state stays O(teams + users) counters, plus the
      `visibility.flip` markers, which are entries of the feed's log and live and are
      compacted with it (a cursor older than the oldest retained marker already yields
      `feed.gap`); no marker is written per principal and change. It is conservative per
      scope: a flip that does not touch a given reader but touches its scope still costs
      that reader one reconcile (a snapshot). A principal learns only that something
      changed in scopes it belongs to, not what. § Resumption uses it.
    - **The local feed has its own flips.** The local daemon applies the rules it cached
      from each hub. When a cache refresh changes a decision for a session of the local
      feed, it appends a `visibility.flip` marker to the **local feed** at that point,
      with the scope tags and hashed counters it cached from the hub (it never mints a
      counter of its own); with no hub there are no rules and no flips, and the local user
      sees their own sessions. The local entry's contribution to `<g>` is the applied
      cached `hc` values under the `cur` key like any other feed's, so a cursor taken
      before a refresh that revoked a session reconciles after it.
  - An unknown or foreign feed, an entry that does not verify, a position before
    what the retained stores hold, or a position **above the feed's committed head**
    (a hub restored from an older backup, which otherwise would make the reader wait for
    events that never come, or skip new ones whose positions it reuses) yields `feed.gap`
    and a snapshot, never a silent skip. A restored hub takes a new `feed_id` unless it
    replicated every event it acknowledged (§ Architecture, step 3).
- Retraction and supersession are the channel spec's; the line format marks them.

**Why this much machinery.** Every part below exists for a requirement, and a part
that no requirement needs was removed (the stored reader positions, `--name` and
`--takeover`, the hub-held handle table, the encrypted position token, the reader-side
dedup prefixes and `settled_through` watermarks, the four derived subkeys, the
32-bit position MAC and the per-reader surrogate keys are gone: D18). What remains, and
why; the section "Cursor and delivery machinery: what it buys" before the Open Decisions
sets the table against simpler designs and recommends:

| Part                                                                       | Serves                  | What breaks without it                                                                                                                                                                    |
| -------------------------------------------------------------------------- | ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Cursor with one entry per feed and `~<g>`                                  | FMON-AREQ4, FMON-AREQ5  | A stateless restart cannot continue exactly, so it either replays everything or skips events                                                                                              |
| Fold-buffer rule on the cursor (`pos` and `before`)                        | FMON-AREQ4, FMON-AREQ8  | Folding saves tokens but a crash inside a window would skip the held events                                                                                                               |
| Permuted hub positions with a 16-bit check, `before` under its own label   | FMON-AREQ12, FMON-AREQ4 | A plain `seq` hands every reader the event rate of sessions it cannot see; a reused permutation lets a reader chain adjacent events; a damaged cursor resumes silently at the wrong place |
| Visibility generation `<g>`, applied-only, flip markers                    | FMON-AREQ4, FMON-AREQ12 | A reader who gained or lost sight of sessions while away would miss or keep them with no signal                                                                                           |
| Random `eid` on every event                                                | FMON-AREQ12, FMON-AREQ4 | `queue` and `id` name sessions and queues the reader may not see; a session routed to two hubs would print twice                                                                          |
| One master key per feed, domain-separated labels                           | FMON-AREQ12             | One undifferentiated use of a key lets a value minted for one purpose pass for another                                                                                                    |
| Origin-held epoch in event keys and question ids                           | FMON-AREQ4, FMON-AREQ6  | A restart or move could reissue an id an agent still holds, defeating "an id is its own staleness check"                                                                                  |
| Hub ingest dedup (`accepted_through` per queue), one commit with the level | FMON-AREQ4              | An outbox resend after a lost acknowledgement would repeat an event, and an event could reach the feed without its level                                                                  |
| Reader-side `eid` set, only for a session routed to two hubs               | FMON-AREQ4, FMON-AREQ15 | The same event arrives through two hub feeds and would print twice                                                                                                                        |
| `reconcile` and the `AH ended` count                                       | FMON-AREQ5              | A restart without state either leaves the model stale or hangs a manager waiting for "all done"                                                                                           |

The generation and the `eid` serve the same requirement seen twice (a reader sees only
what it may), which is why they share one decision point and are not separate
mechanisms.

### Focus

One command, one combined stream by default; `--focus` narrows it, so an
integration that wants only some things still runs a single command and several
differently-focused monitors can run when a harness prefers them.

| Focus       | Delivers                                                                                                                                                                                                                                                                        |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `attention` | events that enter or change an actionable state, their retractions, **the one-time event of a non-actionable ending** (`done`, `killed`: how a manager learns that a worker it waits for has finished), and `session.resumed` / `session.continued` (the session is live again) |
| `executor`  | `executor.*` events                                                                                                                                                                                                                                                             |
| `journal`   | Manager Journal entries and context deltas ([Manager-Agent.md](Manager-Agent.md) FM-AREQ23; `--scope` narrows within it)                                                                                                                                                        |
| `info`      | the non-actionable remainder (`session.slow`, `issue.confirmed`, `session.marked_complete`, …); **not** the ending of a worker, which is in `attention`                                                                                                                         |

The default is `attention,executor,journal`; `--focus` replaces the default list
(`--focus attention,executor,journal,info` is everything). Control lines are
delivered under every focus, and so is `session.hidden`: it is not a control line,
but a focus that dropped it would leave a narrowed monitor with a stale model of a
session it can no longer see. The Manager's canonical monitor is therefore a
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
that need a reply are never held. A line printed while events are held carries the
cursor of § Events (Cursor), which does not pass the oldest held event, so a monitor
killed inside the window loses nothing on resume. `--until-event` flushes what it holds
before it prints its batch and exits.

1. **Per session.** Events of one session within the fold window (2 s) fold into
   the last one _of the same kind_; a different kind is never folded away.
2. **Across sessions.** When at least `burst_fold` (default 5) events of the **same
   kind and the same cause** arrive within the fold window, they are presented as
   one line listing the session ids:
   `AH fold <ts> <severity> <what> n=<N> sessions=<ids> [+K] [<cause-param>...] <position> -> <follow_up>`
   (§ Line format; `<what>` is `state/reason`, and `<position>` is `c=<cursor>`, or
   `[snapshot]` in an attach output), for example
   `AH fold 2026-11-04T11:03:24Z warning provider/usage_limit n=12 sessions=ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE,ses_01JD8Z4CR1F7A2B9C4D6E8GHJK,ses_01JD8Z4CS5K3M7P9Q2R4T6VWXY +9 resumes_at=14:30Z c=c1.L9d1:00000008f3b1-7b8a.a3c:7d21c0e44f08-90ab_~4be10c3a -> ah session list --actionable --launched-by @main`.
   The cause is the part of the event that makes the fix the same: the `reason`
   and, where it applies, `resumes_at`, the executor, or the `outcome`. Ids are never
   truncated individually: the list stops at the line cap and the rest are counted
   as `+K`. The `follow_up` is the reader's own actionable listing, which shows each
   session's state and reason and so includes the ones the line did not name. The
   folded keys count as delivered and their state stays in the snapshot.
3. **Never folded.** Events of different kinds; and every session that needs a
   reply: `input` states, any state carrying a `question`, and `idle/no_report`
   items keep their own line, so a question is never hidden inside a count.
   **`idle/done_reported` folds** (author proposal, D9): such an item is the report of
   finished work and follows the inbox answering timeline whether or not the reader
   acts, so a campaign of 200 workers finishing together costs one line listing the
   ids, not 200 warnings before the automatic answer. Each id is still listed (up to
   the line cap, then `+K`) and the `follow_up` lists all of them.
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
   **Held events are purged first.** When a flip hides a session, or reverses an
   `[entered]` the monitor has not yet printed, the monitor drops that session's events
   from the fold buffer **before** it flushes (and before it prints the `session.hidden`
   line), so a fold flushed after the loss can never name the session or count it in
   `n=` or `+K`; the cursor's held bound is recomputed over what remains. The events
   dropped were never printed, and the reader may not see them under today's rules, so
   nothing it is entitled to is lost.

Serves: FMON-AREQ8.

### Snapshot

`feed.snapshot` begin, one `attention.snapshot` line per selected actionable
session, `feed.snapshot` end. It is the level the edges lead to and replaces
history on first attach, after a gap, and for a session joining the selection. It
is computed from per-session attention, which the relay carries as a level-triggered
upsert, so it is correct even when the events behind it are gone.
A monitor prints it on attach unless told otherwise (§ Resumption);
`--snapshot` prints it and exits (its purpose, below). In the line format the attach
output is, in this order: an `AH-CTL reconcile` line when § Resumption requires it;
the sessions that need a reply (those with a `question`, and `idle/no_report`), each
as an ordinary event line marked `[snapshot]` instead of `c=`, with its ids and its
question and option ids (labels only for readers who hold Drive, § Attention), so it
can be answered without a second command; the other actionable sessions folded by
state and cause (§ Cost control) as `AH fold` lines marked `[snapshot]` in place of
`c=`, so a restart does not wake the reader once per session; the `AH ended` line if there is one (below); and last, **always, even when
nothing is actionable**, one `AH-CTL … snapshot` line giving the count per state
(`snapshot actionable=0` when quiet), the cursor the stream continues from (`c=`) and
the `follow_up` `ah session list --actionable <selector>`. The cursor is on the last
line so it is valid for everything printed above it, and a scheduled agent whose
fleet is quiet still has a cursor to pass to `--until-event --since`, so no event
falls into an unreplayed window. `--snapshot` prints exactly this output, `AH ended`
included, and exits.

**Captured atomically.** The snapshot, its cursor and its visibility generation are one
read. The feed answers a snapshot request with (a) the committed position, (b) the
principal's current `(scope tag, hc)` pairs and (c) the attention of the selected
sessions evaluated under the rule-set version those pairs name, inside one read
transaction (or under the feed's single writer lock on a store without transactions). A
flip committed afterwards is a `visibility.flip` marker **after** the cursor and is
processed in order; one committed before is already in (b) and (c). Without this, a flip
landing between the evaluation and the cursor would show a session twice (evaluated
under the new rules, the marker still ahead) or never (evaluated under the old rules,
the cursor already past the marker), and the second loses a pending question. The same
holds for attach output being printed while a flip arrives: the output comes from the one
captured state, and markers after its cursor are applied afterwards.

**The shown-set.** A monitor remembers the sessions it has shown the reader (printed as
an attention line, an `[entered]` line or an attach-output entry or fold) and not since
hidden or cleared: a set of session ids in the daemon's memory, bounded to `shown_max`
(10 000, author proposal, D18; past it the monitor reconciles: `reconcile`, the attach
output, the set rebuilt) and evicted when a session is cleared (`view_clear_after`),
hidden (`session.hidden`) or leaves the selection. It is what makes the consequences of a
marker differences (`[entered]` only for a session not in the set, `session.hidden` only
for one in it) and so idempotent: a marker replayed, or seen by two paths, adds nothing
the second time. It is lost on a restart, which is why a restart reconciles when `<g>`
differs and otherwise recovers by state.

**Endings the set leaves out.** Non-actionable endings (`done`, `killed`) are not in
the set, so a monitor that attaches without a cursor would never learn that a worker
it was waiting for finished while it was away. The attach output therefore adds one
line counting the endings per **ending class** in the view-clearing window
(`view_clear_after`, § After a session ends):
`AH ended <ts> done=3 killed=1 [ids=<ids>, only when at most 5] -> ah session list --status ended --launched-by @main`.
The classes are `done` (`completed` with `outcome: done`), `killed`, `failed`
(`failed`, and `completed` with another outcome), `crashed` and `lost`; they are the
ending's `reason` with the outcome folded in, so one vocabulary is counted. Counting
rules: the line counts **endings** of the sessions in the reader's **selection** (the
selector or default scope of § The selector flags, then the visibility decision), so a
reader in a busy team does not count a teammate's endings, abnormal ones
included (they are also in the set above, a few tokens of redundancy), whether or not
the session has since been **marked complete**; `complete` clears attention and views and
does not undo an ending, so a count of `done` never goes down because a manager
marked workers complete, only because an ending left the window. A continuation's own
ending counts as its own. The line is omitted when there are no endings and nothing was cleared; when the only change
is that the view-clearing delay cleared abnormal endings it is `AH ended <ts> cleared=<N>`
alone (the grammar allows it). It states a
count, not a history. With `--since <cursor>` the line covers the endings since the
cursor instead of the window and adds `cleared=<N>` for abnormal endings the
view-clearing delay cleared in between; after a `reconcile` it is the since-cursor
form, so the interval the snapshot replaces is still accounted for. The line carries
no `c=`: the snapshot line that ends the attach output carries the cursor. **What is
lost without a cursor:** an ending older than the window, and the identity of endings
beyond the count. A caller that must not miss an ending keeps the cursor
(§ Resumption).

Serves: FMON-AREQ5, FMON-AREQ8.

### Architecture and data flow

```text
 executor A                       hub (star centre)            reader's executor
 ┌───────────────────────┐        ┌──────────────────────┐     ┌──────────────────────────┐
 │ session queues (truth)│        │ feed: seq, feed_id   │     │ local daemon             │
 │ detectors ─▶ attention│─relay─▶│ attention per session│─SSE▶│  merge(local feed,       │─▶ ah agent
 │ outbox (durable)      │◀─acks──│ visibility decision  │     │   hub feed minus own)    │   monitor
 └───────────────────────┘        │ executor.unreachable │     │  + 2-hub eid set (mem.)   │
 executor B … same                └──────────────────────┘     └──────────────────────────┘
        every arrow is carried on a connection the daemon opened outbound to the hub
```

1. **Origin.** Per-session queues and ids on the session's executor stay the source
   of truth. Attention is updated in the same transaction that publishes the event.
2. **Relay.** A daemon copies **every** admitted event of the sessions it registered
   with a hub, together with the attention level in force when it was written, into a
   durable **outbox row** (an event and its level are one row) and sends the rows over
   its existing outbound hub connection ([Auto-Daemonization.md](Auto-Daemonization.md)
   § AHR streaming upstream). A row is deleted when **every hub the session is routed to**
   has acknowledged it (per-hub acknowledgement state: a hub that is down holds the row
   for itself only). Nothing is withheld from the hub. An outage only grows the outbox;
   on overflow, per hub, it drops the oldest non-actionable rows, relays a `feed.gap`
   that names no session (that hub moves its `accepted_through` for the affected queues
   past the dropped ids with it, and forwards the gap only to readers who can see a
   session on that executor). On a clean shutdown the daemon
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

   **Secondary daemons.** Auto-Daemonization item 6 gives the daemon-channel stream to the
   machine's **primary** daemon only (a secondary daemon, on a custom ACP socket or an
   isolated state root, does not claim the device id). A session on a secondary daemon is
   therefore reachable by the hub for neither the relay nor the daemon-verified answer
   through this channel; it is visible on its own executor's local feed (`--local`) only,
   until that spec lets each daemon open a channel (a pending amendment, § Dependencies).

   **Registration metadata.** For the visibility decision the hub needs, per
   session and kept current by upserts: the launcher session id, the executor, the
   `incognito` flag, the launching user, and the resource set (repository ids and
   data-source names, never paths or contents). Auto-Daemonization item 6 says a
   server learns only the agent, machine name, description, times, status and
   events, "never its working directory or prompt"; sending resource ids and the
   launcher id widens that list, which the operator's decision that everything goes
   to the hub permits and which is a pending amendment to that item (§ Dependencies).
   Summaries are produced by the substrate from fixed templates; a
   `trust: external` summary is relayed because the hub holds everything, delivered
   only to readers who hold Drive (§ Attention, Who sees agent-written text), and
   marked wherever it is shown.

3. **Hub feed.** In one transaction the hub appends each event (assigning `seq`),
   upserts the attention level that rode in the same outbox row, and advances
   `accepted_through` for the event's `(queue, epoch)`; a resend at or below it is
   dropped and acknowledged again (§ Events, Dedup). One commit is what lets a snapshot
   and a cursor agree: an event never reaches the feed without its level, and a cursor
   past an `input` event never sits beside a level that still says `ok`. The hub
   persists `accepted_through` and the visibility counters (with their markers, in the
   markers' transaction), so a restart repeats no hashed counter and re-accepts no
   resend. It **accepts events and attention for a
   session only from the daemon that registered it** (the registrant is the pair device
   and daemon instance) and rejects a mismatch, so one
   daemon cannot preempt or forge another's session; the one exception is a superseded
   registrant's unsent events for the epochs it held (§ Events, Epoch), and its
   attention upserts lose to the new registrant by `(epoch, version)`. A routine
   re-registration by the current registrant at its current epoch is accepted unchanged;
   it rejects an epoch below the highest it has accepted for the session and returns that
   floor to the current registrant only; any other daemon's registration of
   an existing session id is rejected, and a different executor takes a session only
   through an authenticated executor migration that supersedes the old registrant (§ Events,
   Epoch; the amendment of Session-Leadership-Migration.md, made 2026-11-05). An event whose id is
   above `accepted_through + 1` for its queue is accepted and the hub appends a gap
   marker for that queue (the first event of a queue at a hub sets its base instead). A row the hub rejects for good
   (`session_exists`, `superseded`, not the registrant) is dropped by the daemon, counted
   in its `event_relay` state, and never blocks the rows behind it; a transient error is
   retried in order. It serves `GET /api/v1/feed/events`
   (SSE, `Last-Event-ID`/`since`, selector and focus as query parameters) and `GET
/api/v1/feed/attention`. Every delivery passes the session visibility decision
   (below), never trusting the event. `ah session list` reads the same attention.
   The hub owns `executor.unreachable`. **A hub restored from an older backup** takes a
   new `feed_id` unless it replicated every event it acknowledged, so every cursor taken
   before the restore yields `feed.gap`, and each executor resends the full attention
   level of its sessions on re-registration, so the snapshot after a restore is correct
   although the acknowledged outbox rows are gone.
4. **Merge.** The reader's local daemon serves the same endpoints for its own
   sessions and, in connected-hub mode, subscribes to each hub's feed with
   the hub's events for its own origin excluded, so each of the reader's own
   sessions has exactly one source (a session of another executor routed to two hubs is
   the multi-hub case of § Events, Dedup). **Exclusion is by the session's current
   registrant**: after a move, the old executor's daemon is superseded and stops serving
   the session's attention (it keeps its old queue and journal as history, and its late
   events are informational, § Events, Epoch), so the old executor's local feed cannot
   show a stale `Dormant` level beside the live one served by the hub. **A daemon's local
   feed serves one principal**, the user the daemon runs as (a shared executor runs one
   daemon per user, [Auto-Daemonization.md](Auto-Daemonization.md)), so its plain
   positions reveal no one else's event rate. **The local part obeys the same visibility decision**: the local daemon
   evaluates it with the last rule set and session metadata it received from the hub
   (cached, so a revocation reaches the local part as soon as the daemon is
   connected, and a daemon that has never connected has no rules to apply). **The
   launcher exception needs no rules**, so it applies even to a daemon that has never
   connected or is offline: a manager always sees the workers it launched; for any
   other session such a daemon has no rules and shows the local user only their own
   sessions. With no hub configured (a single-user setup) the local daemon serves the
   local user's own sessions to that user, the only reader there is. `--local` never
   contacts a hub, so it **cannot learn a visibility change**: it applies the
   cached rules, reports the generation `~<g>` of that cache, and a revocation reaches
   it only when the daemon next syncs, after which a cursor taken earlier reconciles
   (D1). The local daemon also serves the default scope's own-queue part from the
   local feed (§ Events, Cursor). **A reader of two or more hubs merges a session's
   levels** by the greater `(epoch, version)` of its attention (a tie goes to the default
   hub), and a session is `unknown` only when **every** hub that carries it has been
   silent for `source_timeout`. It keeps one position per source and, for each attached monitor, the shown-set and
   (only while it reads two or more hubs) the `eid` set of § Events, Dedup in memory only,
   and stores nothing under a name; the position is what each printed line's cursor carries, so a caller resumes
   from the last line it read (at-least-once: a crash between a line being written and
   the caller reading it repeats that line, and the cursor makes the repeat
   recognizable).
5. **Reader.** `ah agent notifications` talks to its local daemon, auto-spawned as for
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
  (every event line carries one, `c=`; the last line of the attach output carries
  one too). A cursor from another feed, pointing before what the retained stores
  below still hold or above the feed's head (a hub restored from an older backup keeps
  no promise about positions it no longer has), or that does not verify, yields `feed.gap` and the actionable set, never a silent skip.
  **A bare integer** is an own-queue event id and keeps its meaning in the default
  scope: it applies to the own-queue part exactly as today (events of the own queue
  with a larger id), while the fleet part starts as with no cursor, because an
  own-queue id says nothing about fleet positions (so the actionable set is printed
  and its snapshot line gives the cursor to use from then on). The default scope's
  implicit `--launched-by` does not count as a selector for the refusal of § The
  command; an explicit selector or several `--session` with a bare integer is exit 2.
  Where the same event reaches both parts (a same-executor child's `session.finished`
  is in the own queue and in the fleet part) it is one event with one key from one
  source, the local feed (§ Events, Cursor), evaluated once against the union of the
  two selections, so nothing is delivered twice and no dedup state is involved. **Replay is evaluated against the rules in force now**, never the
  rules of the time of the event: an event the reader could not see today is not
  replayed, and history from before the reader was granted a session is withheld
  (nothing is retroactively granted). **Visibility changed in between.** If the
  cursor's `~<g>` differs from the principal's current visibility generation, or the
  set of feeds differs from the cursor's (a hub added or removed), then something
  that decides what the reader may see has changed (a loss, **or a gain**: a grant
  added, a session made visible, a team joined, **or a selection change**: a successor
  record or an alias re-point that moved existing sessions into the reader's chain), and
  the monitor has no memory of what
  it showed before the restart. It prints `AH-CTL <ts> reconcile visibility changed
since the cursor; discard the sessions you hold and rebuild from the set below`,
  then the attach output of § Snapshot (the snapshot of today's level, the `AH ended`
  line in its since-cursor form and the snapshot line), and **continues from the
  snapshot's cursor, not from the old one**: the interval between is replaced by the
  level, and in-band says so. Non-actionable events inside that interval are not
  replayed (the `AH ended` line accounts for endings); this is the one place where a
  resume trades replay for the level, and it announces itself. A session the reader
  gained appears in the snapshot, which is how test 26's "only its snapshot line
  appears" is produced. The line names no session, since naming one would confirm to
  the reader that a session it can no longer see exists. When a `feed.gap` is printed for the same attach (a foreign or wiped feed, an entry that does not verify), `reconcile` is not: the gap's attach output already rebuilds the model, and printing both would say the same thing twice. The reason-free
  `session.hidden` line is therefore produced only by a running monitor, for a session
  that monitor itself showed, and only on the delivering side (never stored).
- **A hub unreachable at attach** (author proposal, D14). A feed the daemon cannot reach
  when a `--since <cursor>` attach starts has no current `(scope tag, hc)` pairs and no
  way to verify its entry, so `<g>` cannot be compared. The monitor treats it as a feed
  that joins later: it prints `AH-CTL source.degraded hub=<name> ...` for that hub once,
  reads the other feeds as usual (a `reconcile` over the reachable feeds if their
  generation differs, and the attach output for them), keeps the unreachable hub's
  entry **unchanged** in every cursor it prints meanwhile, and marks that hub's sessions
  `unknown` after `source_timeout`. When the hub returns, its entry is verified then: a
  good one resumes that feed after it, with its actionable sessions arriving as
  `[entered]` lines under the selection-change rule; one that does not verify is a
  `feed.gap` for that feed alone. The other feeds never wait for it. A hub the user
  removes from the configuration while a monitor runs leaves the selection the same way
  it joins: one `AH-CTL scope.narrowed hub=<name> removed from the configuration`, its
  entry dropped from later cursors (the feed set then differs, so a later resume
  reconciles), and its sessions are no longer read and not shown as `unknown` for ever.
- **Recovery by state.** Without a cursor, a monitor prints on attach the currently
  actionable set (the attach output of § Snapshot, ending in the snapshot line with
  its cursor), then streams events after that cursor. A restart therefore loses nothing that still
  needs action, and an event that has already stopped needing action is not
  replayed. `--since now` skips the set; `--since start` replays what the retained
  stores hold. Printing the set at every attach is the operator's decision (2026-11-04), as are stateless coexisting monitors.

`--until-event` is the same rule in blocking form, and **its batch is events only**:
it exits with the next event line (an `AH`, `AH~`, `AH=` or `AH fold` line carrying
`c=`) after the cursor. The attach output of § Snapshot (`reconcile`, the `[snapshot]`
entries, the `AH ended` line, the `snapshot` line) is a **preface**: it is printed and
is never by itself a reason to exit, so a quiet fleet, or one with only ended
sessions, prints its `snapshot` line (with the cursor) and goes on blocking. Three
cases (author proposal, D4 and D14):

- With `--since <cursor>` and no visibility change, there is no preface: the next
  event after the cursor is printed and the command exits.
- With `--since <cursor>` when visibility changed, it prints `reconcile` and the
  preface, then keeps blocking for the next event after the **snapshot's** cursor and
  exits with that event, not with the preface. This is what keeps a busy team's
  re-arm from looping: even if `<g>` has moved, a run costs one preface and then
  waits, instead of exiting at once on every run.
- Without `--since` it prints the preface and, **if the preface held a non-empty
  actionable set, exits with that set as its batch**; this is the one exception to
  "events only": a caller that asks without a cursor is asking what needs it now, and
  the set is the answer. Otherwise it blocks as above.

It stores nothing, so an agent that died before reading an event simply re-runs it.
**The re-arm form is `--until-event --since <cursor of the last line read>`.** A
re-arm without a cursor is correct but is paid for: while anything stays actionable (a
crashed worker waiting for `complete`), every run exits at once with the same set, and a
harness that wakes its agent on exit wakes it once per run. The first run therefore
prints its continue-from cursor on the `snapshot` line (`c=`), so the agent always has
one to pass. A non-actionable ending is reported once as an event and appears in the
attach output only as the count of § Snapshot; an agent that waits for "all workers
done" re-arms with the cursor, or reads that count.

**No retention of its own.** The monitor keeps no store of results and has no
retention setting. The stream is derived from data Agent Harbor retains anyway: the
per-session queues at the origin, the AHR session recordings and the Manager journals.
For replay across executors the hub also holds the events its executors relayed to it,
as the hub's copy of the session's retained history, and the hub's `seq` is the order
of that log. **Said plainly:** no spec read for this draft states how long a hub keeps
per-session notification-queue events (Auto-Daemonization says only that a server
learns "events"; `REST-Service/API.md` mentions a notification queue for finalization
and feedback only), so this spec **assumes** (confirmed by the operator, 2026-11-05) that the hub keeps a session's relayed
events for as long as it keeps that session's record and recording, adds no expiry
setting of its own, and treats the log as a copy of data retained elsewhere, not a store
of results. If the operator wants a different lifetime that is a decision about the hub's
session history, not about the monitor (D17). The only state specific to monitoring is
the in-memory state of each attached monitor (its shown-set, § Snapshot, and, for a
reader of two or more hubs, a set of `eid`s, § Events, Dedup; both bounded), the hub's
`accepted_through` integers (one per queue, next to the attention it keeps), and the
visibility-generation counters and `visibility.flip` markers (O(teams + users) counters;
the markers are entries of the feed's log and are compacted with it). Nothing in this spec
promises replay beyond what those stores keep; when they have less, the reader gets a
gap notice and a snapshot.

**A hub that appears while a monitor runs** (the reader's daemon connects to
another hub, or the reader joins a team on another hub) is a feed added to the
selection: its actionable sessions arrive as `attention.snapshot` lines under the
selection-change rule (§ The selector flags), the cursor gains its entry, and a
a fourth hub is named in a `scope.narrowed` line and not read (§ Events, Cursor). A hub
that goes away is `source.degraded`, then `unknown` for its sessions (D14).

**Failure behaviour.**

| Failure                                                                               | Reader sees                                                                                                                                                                                                                                  |
| ------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Hub unreachable from the reader's daemon                                              | `source.degraded` once; local sessions keep flowing; hub-sourced sessions become `unknown` after `source_timeout`; on return, retraction and a resume from its cursor                                                                        |
| Hub unreachable from executor A                                                       | once the executor's presence threshold passes (FOBS-AREQ10/11; `source_timeout` only where none exists) the hub raises `executor.unreachable` for A's sessions; on reconnect the outbox drains (`late`) and `executor.recovered` follows     |
| Executor A down, daemon killed                                                        | `executor.unreachable`; sessions `unknown`                                                                                                                                                                                                   |
| Executor A shut down cleanly                                                          | deregistration: its sessions are `ended` or `unknown/deregistered` without an alarm                                                                                                                                                          |
| Hub database replaced, or restored from an older backup                               | new `feed_id` (a restore keeps the old one only if it replicated every acknowledged event): `feed.gap`, snapshot; the executors resend the full attention level of each session on re-registration                                           |
| A cursor position above the feed head                                                 | `feed.gap` and the attach output, never a wait for events that will not come                                                                                                                                                                 |
| Local daemon down and cannot start                                                    | exit 75 with a stderr message; a harness that supervises the process sees the exit                                                                                                                                                           |
| Monitor killed and restarted                                                          | without a cursor, the actionable set and the `AH ended` count on attach, then live events; with `--since <cursor>`, continuation that never skips (a crash inside a fold window replays the held events); repeats are recognizable by cursor |
| Monitor restarted with `--since <cursor>` after visibility changed (a loss or a gain) | the cursor's `~<g>` differs from the principal's generation, or the feed set differs: `AH-CTL reconcile`, then the attach output; no session is named                                                                                        |
| Session not registered with any hub                                                   | visible only on its own executor's local feed (§ Dependencies)                                                                                                                                                                               |
| Hub unreachable when a `--since` attach starts                                        | `source.degraded hub=<name>` once; the other feeds attach normally; the hub's cursor entry is kept unchanged and verified when it returns (§ Resumption)                                                                                     |

No step reads a multiplexer. Recognizers read the recorded PTY stream and proxy
traffic the daemon already holds.

**Relation to Fleet Observability** ([Fleet-Observability.md](Fleet-Observability.md),
planned, operator decisions of 2026-11-04). Names are in § Vocabulary. Beyond names the
two specs overlap in four places; none is a conflict, and the middle two are
alignments this spec proposes (D16):

- _Key events are log lines; monitor events are queue events._ FOBS's key events are
  structured log lines with `snake_case` names (`upstream_server_offline`,
  `executor_heartbeat_rejected`, …) read with `ah daemon logs`. The events here are
  notification-queue events a reader subscribes to. They share no names and no store;
  one condition can appear in both (an executor going away is a log line there and
  `executor.unreachable` here). FOBS-AREQ15 (the daemon keeps no in-memory history of
  events) is not touched: the local feed is an index over events the queues already
  retain, not a ring of log events.
- _One notion of an executor being gone._ FOBS-AREQ11 makes the hub's presence state
  for each **enrolled** executor (`available`, `stale`, `degraded`, `lost`, with
  `lastHeartbeatAt`) the executor's health, and `executor.unreachable` and
  `executor.recovered` are derived from that state's transitions into and out of `degraded`,
  not from a second detector. A **direct** (non-enrolled) daemon has no such state:
  FOBS-AREQ10 gives only its "last heard" (the latest of registration, accepted upload
  and the origin's reverse stream being connected now), defined per direct **session**, and no
  transition; this spec applies it per direct **daemon** (the origin device, whose sessions
  share one reverse stream). For a direct
  daemon `executor.unreachable` is raised when its reverse stream is not connected and
  its last heard is older than the threshold, and `executor.recovered` when either
  returns. The threshold is FOBS-AREQ11's count of missed heartbeats (3 for `degraded`), which this spec does not restate, and `source_timeout`
  (90 s) is only the monitor's own figure for a source that has no presence threshold,
  such as a hub as seen from a reader's daemon (FOBS-AREQ10 and
  FOBS-AREQ11, amended 2026-11-05: the transition source for both kinds of executor, the "last heard" per origin
  device rather than per session, and the threshold).
- _Routing._ A session's events are relayed to the hub(s) the session is routed to,
  the ones it is "owed" to ([Session-Routing.md](Session-Routing.md); FOBS § 3
  `upstream_session_owed`), so a session routed to one hub appears only in that hub's
  feed, which is why a reader may read several hubs. Whether the event outbox shares
  the session-upload outbox machinery is open; FOBS-AREQ6 puts a session's upload
  state in `ah sessions show`, and the event relay's state (outbox depth, last
  acknowledged position) would appear beside it under its own key, **`event_relay`**: the
  existing `relay` of FOBS means the live recorder's watchdog state
  (`live_relay_stalled`), and the two must not share a name.
- _Executor health on the wire._ `GET /api/v1/executors` (FOBS-AREQ11) and the
  `executor.*` events report one state; neither is the other's source of truth.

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
  **session-bound monitor** (the bootstrapped one, or any `ah agent notifications` run
  inside a session) the principal the session runs as, which is the launching user
  carrying the session's capability token, **together with its own session id**. A
  session never gains rule grants of its own; it presents its launching user's. The
  user-level launcher exception does not carry over to a session-bound monitor: it is
  evaluated on that session's **reader chain** only (§ Membership: the session, the
  sessions it continues, its alias predecessors), so a sandboxed worker that shares
  its user's principal does not see what the user's other managers launched. The
  incognito audience is evaluated the same way: the **launching user** is a member of
  it only for a person at a terminal, never for a session-bound reader (Vocabulary),
  so a worker running as user U cannot match "launching user" for an incognito session
  that U launched through another manager.
- **Rule 1 (operator).** A reader sees a session only when it can access **all** of
  the session's resources, as the access model below defines it (team gate,
  `session.observe` for every project, `data_sources` scope).
- **Rule 2 (operator).** A session whose resource set is empty is visible to every
  reader that can reach the workspace under the existing org and team membership
  ([Organizations-and-Teams.md](Organizations-and-Teams.md)), unless it is
  **incognito**; an incognito session is visible only to its **incognito audience**
  (Vocabulary). Rule 2 replaces only the resource checks (steps 2 and 3 of the access
  model); it does **not** bypass the team gate (step 1): a non-member of the session's
  team does not see it, and a resource-less session in a personal profile is visible
  to whom [Resource Ownership](Organizations-and-Teams.md#resource-ownership) says.
  A session that later becomes resource-bearing is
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
  workers touch. "It" is the reader chain (§ Membership), so a manager brought back by
  `ah session resume --agent` keeps the workers its predecessor launched. Incognito
  never hides a session from its launcher chain. The exception needs no rules and so
  holds offline and on a daemon that has never connected (§ Architecture, step 4).
  Anyone else follows Rules 1 and 2.
- **Where it runs:** at the hub, **per event** and per snapshot delivered to a reader,
  so a reader never receives what it could not have read at the source. **Every
  output path calls the one decision**, and the list is closed: the selector; event
  lines and their JSON, including `queue`, `epoch`, `id` (replaced by the event's random
  `eid` for a queue owner the reader cannot see) and `launched_by`; the
  snapshot and its `[snapshot]` lines; `attention` in `ah session list`; `follow_up`;
  executor events and their `affects` counts and ids; folds, which count and name only
  visible sessions; gap notices; journal entries; the `AH ended` and `cleared=` counts, which cover visible sessions only;
  `reconcile`, which names none; `session.hidden`; the cursor (its generation moves for
  members of a scope, never naming a session) and the `visibility.flip` markers behind
  it, which name a scope and carry a hashed counter, never a session, and reach the members of that scope, old and
  new; and the feed endpoints. The local
  daemon applies it to the local feed (§ Architecture, step 4). A field that would
  name a session the reader may not see is omitted: `launched_by` is dropped when the
  launcher is hidden from that reader. The alternative, evaluation at the origin, is
  stricter but harder to keep consistent (D1).

**The access model.** The decision reuses the existing team and organization
authority model and adds to it; it does not introduce a parallel rule table. The
model was read in [Organizations-and-Teams.md](Organizations-and-Teams.md)
(§ Membership and Access: team roles `team_admin | member | viewer`; access to a
team-owned resource needs team membership **in addition to** the org-context grant
and share/RBAC, and team membership never widens org authority),
[Organizational-Context.md](Organizational-Context.md) (§ `org` configuration schema
and § Request categories: grants on `[[org.roles]]`, scoped by `projects = [...]`,
people in `[[org.people]]`; the effective permission is the intersection of the
agent's consent boundary, compiled from the Manager's mandate, and the person's role
grants; approval: pending, replacing "the session's consent boundary") and
[Session-Sharing.md](Session-Sharing.md) (§ Access Control, Baseline: Drive needs
`task.steer` for the session's project, and an under-granted caller is capped at
Suggest). The operator approved this design (2026-11-04, FMON-AREQ21): a reader may see a session when all three hold:

1. **Team gate.** The reader is a member of the session's team at `viewer` or above
   (`team_members`, resolved at the `grantee_resolver` seam). A session in a personal
   profile passes this gate for its owner and for organization operators
   ([Resource Ownership](Organizations-and-Teams.md#resource-ownership)).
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
- **A repository that maps to no project** (author proposal, D2) is covered only by a
  role with **no** `projects` key, the same unscoped reading
  [Organizational-Context.md](Organizational-Context.md) gives a role that lists none
  (its `founder` example): such a role applies to every repository, mapped or not. A
  role with a `projects` list never covers it. Once rules are in force a session that
  touches an unmapped repository is therefore visible only to unscoped roles and
  through the launcher exception.
- **Observation is not gated by the consent boundary** (author proposal, D2). For
  an agent caller, completing and answering are acts the operator delegates, so they
  are intersected with the boundary (§ Completing a session, § Acting on events).
  Observing changes nothing and delegates nothing: the agent reads what its principal's
  grants and the launcher exception already admit, so no `allow_*` flag bounds
  `session.observe`, and the amendment to the consent-boundary mapping in
  Organizational-Context.md carries a row for `session.complete` only, with
  `session.observe` marked read-only (§ Dependencies).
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
  same `session.hidden` line. `session.hidden` is **synthesized per reader** by the
  delivering side when a decision flips for a session that reader was shown, and is
  never stored: a persisted journal or feed entry would be readable by others, and its
  existence would itself say something. It follows the shape of § Line format with only
  the session id, no alias, no executor and a fixed summary.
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
ah agent notifications [SELECTOR] [--session <ID>...] [--local | --hub <NAME>]
                 [--focus <FOCUS>...]
                 [--since <CURSOR|start|now>] [--snapshot | --until-event]
                 [--format line|json | --json] [--database <PATH>]
```

| Flag                           | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| selector flags                 | § The selector flags                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `--session <ID>` (repeatable)  | Exactly these sessions (id, prefix, `@alias`). One id and nothing else is today's command: its `--since <event-id>` and exit-at-end                                                                                                                                                                                                                                                                                                                                   |
| `--local`                      | This executor's sessions only, never contacting a hub                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `--hub <NAME>`                 | One hub's feed, resolved as for `ah sessions --hub`; default: the federated view (the option is spelled `--hub` once FOBS-AREQ16 lands and `--server` until then, in all three commands)                                                                                                                                                                                                                                                                              |
| `--focus <FOCUS>`              | Narrow the combined stream to these groups (§ Focus); comma-separated or repeated                                                                                                                                                                                                                                                                                                                                                                                     |
| `--since <CURSOR\|start\|now>` | Resume from a cursor a line carried (the command stores nothing, so passing the last cursor read to the next `--until-event` is how a caller acknowledges what it read). A bare integer is an **own-queue event id** (so existing re-arm instructions keep working): in the default scope it applies to the own-queue part only (§ Resumption), and it is refused with an explicit selector or several `--session`. Extends the id-only `--since` of `ah inbox watch` |
| `--snapshot`                   | The attach output of § Snapshot and exit: the actionable set in the stream's own line format, **plus** executor-level alarms, the `AH ended` count, and always the snapshot line with the cursor to continue from (also when nothing is actionable). Stateless and idempotent. This is what `ah session list --actionable` cannot give: a cursor consistent with the stream, so a scheduled agent can follow it with `--until-event --since <cursor>` without a gap   |
| `--until-event`                | Print the next event(s) and exit 0: the blocking form for a background command whose exit wakes its caller. The attach output is a preface that does not end it (§ Resumption). It stores nothing; re-arm with `--since <cursor of the last line read>`                                                                                                                                                                                                               |
| `--format line\|json`          | `line` (default; § Line format) or `json`, one object per line                                                                                                                                                                                                                                                                                                                                                                                                        |
| `--json`                       | Alias of `--format json`, so the flag reads as in `ah session` and `ah inbox`                                                                                                                                                                                                                                                                                                                                                                                         |
| `--database <PATH>`            | As today; single `--session` on this executor only. Refused with a fleet scope **except** the lone own-session form below                                                                                                                                                                                                                                                                                                                                             |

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
command), so they need no change (☐ planned: without `--database`), and the monitor they start becomes a manager's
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
actionable blocks until there is an event; it never exits immediately, and a lone
`snapshot` or `AH ended` line does not end it. `--snapshot`
with nothing actionable prints the snapshot line alone (`snapshot actionable=0` and
its cursor) and exits 0.

**Exit status** (the numbers are author proposals the operator accepted as "any
sound choice is fine"). The shape follows the CLI specs that define a table, such as
[CLI/account-limits.md](CLI/account-limits.md) § Exit status (0 success, 1 error, 2
usage, then specific codes from 3), over the general `0` success / non-zero otherwise
of [CLI/README.md](CLI/README.md) § General Exit Codes.

| Status | `ah agent notifications`                                                                                                                                                          | `ah session prompt --answer`                                                                                                                                                                                                                      | `ah session complete`                                                                                                                                                                                                          |
| ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 0      | `--snapshot` or `--until-event` printed; a stream ended because its scope ended (the single `--session`, or the own session in the default scope)                                 | the answer is in place: the keys were sent and landed, or `already_answered` (nothing sent)                                                                                                                                                       | every named session was marked complete (or, with `--undo`, unmarked)                                                                                                                                                          |
| 1      | An error: an unreadable database, a daemon refusal not listed below, a `--session` the caller may not see ("no such session"), the sandbox route missing for an explicit selector | An error: no such session (including one the caller may not see), the daemon could not be reached                                                                                                                                                 | As `--answer`, for any named id that is unknown or invisible, or a stop of a running session that failed                                                                                                                       |
| 2      | Usage: no scope outside a session, `--database` with a fleet scope, a bare integer `--since` with a selector, a `--since` that is not a cursor, `start`, `now` or an integer      | Usage: no `--answer`; `--text` given for an option that takes none, containing a control character, or longer than `answer_text_max`                                                                                                              | Usage: no `SESSION_ID`                                                                                                                                                                                                         |
| 3      | (not used)                                                                                                                                                                        | Refused, nothing further sent: the prompt changed (`stale_question`, `no_question`, `unsettled`, `no_such_option`, `not_landed`, `interrupted`; the current prompt is printed), or `denied` (the caller lacks Drive or the consent-boundary flag) | Refused, nothing changed: its ending is only `lost` (unconfirmed), a stop of a running session was refused, `denied` (the caller lacks `session.complete` or the boundary flag), or with `--undo` `cleaned_up` or `not_marked` |
| 75     | The stream cannot be maintained (the local daemon cannot be reached or started): restart it                                                                                       | (not used)                                                                                                                                                                                                                                        | (not used)                                                                                                                                                                                                                     |

**Choices behind the table.** A missing sandbox route is neither a usage error (the
flags are right) nor transient (re-running the same command in the same sandbox
cannot succeed), so it is exit 1, not 2 or 75. A cursor that is well-formed but cannot be resumed (a damaged digit that leaves it
well-formed, another principal's, a foreign or old feed, a position above the head) is not
an error at all: the same stream prints `feed.gap` and the snapshot (§ Resumption),
so exit 75 is kept for a stream that cannot be maintained. A `--since` value that does
not even parse (it does not match the cursor grammar, upper-case hex included, and is not
`start`, `now` or an integer) is a usage error, exit 2, with the message `not a cursor`,
because no stream could be correct for it. `already_answered`
succeeds without sending keys, which is why exit 0 for `--answer` means "the answer
is in place", not "keys were sent". `ah session complete` takes several ids and
handles them independently, in order; it exits 0 only if every id was marked,
otherwise with the highest-ranked failure (1 over 3), with one stderr line per failed
id, and the ids already marked stay marked (the mark is per session). `--undo` follows the same rules.
"No such session" and "a session the caller may not see" are one answer (§ Session
visibility).

`75` is `EX_TEMPFAIL` of BSD `sysexits.h`
(<https://man.freebsd.org/cgi/man.cgi?query=sysexits>): a temporary failure the
caller should retry. No existing Agent Harbor spec uses it or cites `sysexits.h`; it
is chosen because it is the upstream convention for exactly that meaning, and a
supervisor can tell "restart me" from an error. **Compatibility:** today's
`ah agent notifications` (`crates/ah-cli/src/agent/monitor.rs`) returns an `anyhow` error
on a failed read or a refusal, which the CLI maps to status 1, and exits 0 when the
session ends; a supervisor that restarts on any non-zero status keeps working, and
one that distinguishes 1 from 75 can now tell a transient loss from a fault. `3`
for a refused menu answer does not clash with `CLI/session.md`, which defines no
exit-status table for `ah session prompt` (the existing failed-prompt case exits
non-zero without a number).

**Monitors coexist.** There are no reader names. Any number of monitors may run
over one scope, including inside one session, and each independently receives every
event matching its scope (the operator's question: what is the issue with everyone
getting the events they request?). A hand-started `ah agent notifications` beside the
proxy-bootstrapped one is not a conflict and nothing exits, takes over or
flaps. The caller's cost is the duplicate lines (§ One-liners). Because the
bootstrapped monitor already covers a session in Agent Harbor, the agent has nothing
to start by hand there.

**Presence and delivery records for the proxy** (open decision, D4). The proxy's
first-response bootstrap needs to know whether **at least one** live monitor covers
the session, and the Active Proxy note needs to know which events a monitor has
already put in front of the agent. The channel spec records one heartbeat row per
queue, reader `monitor`
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § `ah agent notifications`:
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
instances (a stale instance's row is ignored). An instance is also ignored for that
minimum once its delivery position has not advanced for `delivery_stall` (default 5
minutes, author proposal, D4) while events were pending, even if its heartbeat is
fresh: a monitor whose stdout is wedged but whose process lives must not pin the
minimum for ever and make the note re-deliver everything. The minimum can cost an occasional
duplicate (the note delivers what the laggard has not delivered); it can never lose
an event. The monitor's own read of the note's `proxy-inject` position is read-only
and unchanged, and the hook's `hook:<session>` reader keeps its own stored position as
today (it is the notification hook, not a monitor). **Garbage collection and the starting position** (author proposal, D4): a monitor withdraws its two rows when it exits cleanly, so an `--until-event` re-arm normally leaves none behind; rows of an instance that died are removed once their heartbeat has been stale for 10 minutes (`instance_gc`), by whichever daemon next reads the queue's presence. A new instance's `monitor-delivered:<instance>` row starts at the position from which it will deliver: the queue head at attach when it has no cursor (it prints the set as state and events after the head), the cursor's own-queue id for `--since <int>`, and `0` only for `--since start`, which really will deliver everything. A new row never starts at 0 by default, so it cannot pin the minimum and make the note redeliver the queue.

**The default format changes.** Today the command defines only `json`, as its
default. The default becomes `line` for every scope, because the plain-text line is
the most token-efficient form (FMON-AREQ8); `--format json` is the explicit,
unchanged machine form. What the repository showed when this was written:

- The proxy's bootstrap runs `AH_SESSION_ID=<id> <ah> agent monitor --session=<id>
--database=<path>` with no `--format`
  ([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § The bound
  command). Its output is read by the agent as a tool result, not parsed, so it
  simply becomes cheaper. The command string does not change (☐ planned: without
  `--database`).
- The only parsers of the default output in the repository are tests, which decode
  one JSON object per line: `crates/ah-cli/tests/monitor_bootstrap_harness.rs`
  (the `one event per line` check) and the `ah agent notifications` tests in
  `crates/ah-cli/tests/agent_monitor.rs`. They pass `--format json` after this
  change (§ Tests to add, item 15).
- **This is a breaking change for any external script** that parses the default
  output; it must add `--format json`. Release notes say so (D6).

Serves: FMON-AREQ1, FMON-AREQ8, FMON-AREQ9, FMON-AREQ13.

### Line format

For harnesses that wake on each stdout line (Claude Code's Monitor tool) and agents
that read text. Stable, prefix-greppable, one event per line, and **implementable by
a parser from this section alone**: the grammar is complete, the shapes table says
which lines use which parts of it, and the examples are valid sentences of it (the
golden test of § Tests to add, item 14, parses them with a parser written from the
grammar).

```abnf
line         = event-line / fold-line / ended-line / snapshot-line / ctl-line

event-line   = plain-line / retract-line
plain-line   = "AH" SP header SP position *(SP field) *(SP marker) ":" SP summary SP "->" SP follow-up
retract-line = ("AH~" / "AH=") SP header SP "c=" cursor SP "of=" of-target *(SP field) *(SP marker)
               ":" SP summary SP "->" SP follow-up       ; "of=": the line retracted or replaced
of-target    = cursor                          ; a line that carried a cursor
             / id "/" ( qid / state )           ; an attach-output entry, which carried none: its session and
                                               ; question id, or its session and attention state
header       = ts SP severity SP what SP sid SP alias SP exec
position     = "c=" cursor / "[snapshot]"      ; "[snapshot]" only on attach-output entries
field        = "resumes_at=" when
             / "count=" 1*DIGIT
             / "inbox=" ("waiting" / "drafted") "@" when
             / "affects=" 1*DIGIT
             / "ids=" idlist [SP "+" 1*DIGIT]
             / "q=" qid SP ( "kind=" qkind SP "opts=" 1*DIGIT      ; no labels (no Drive)
                           / "opt=" ( "-" / opt *(SP opt) ) )      ; "-": unrecognized
opt          = oid [ ":" DQUOTE label DQUOTE ]  ; label only for readers who hold Drive
marker       = "[late]" / "[entered]" / "[external]"  ; in this order when several; "[entered]": the session joined the selection

fold-line    = "AH fold" SP ts SP severity SP what SP "n=" 1*DIGIT
               SP "sessions=" idlist [SP "+" 1*DIGIT] *(SP cause-param)
               SP position *(SP fold-marker) SP "->" SP follow-up
fold-marker  = "[entered]"                       ; a fold of sessions that joined the selection
cause-param  = "resumes_at=" when / "executor=" exec / "outcome=" 1*(ALPHA / "_")

ended-line   = "AH ended" SP ts ( 1*(SP class "=" 1*DIGIT) [SP "ids=" idlist] [SP "cleared=" 1*DIGIT]
                          / SP "cleared=" 1*DIGIT )                 ; "cleared=" may stand alone
               SP "->" SP follow-up
class        = "done" / "killed" / "failed" / "crashed" / "lost"
snapshot-line = "AH-CTL" SP ts SP "snapshot" 1*(SP (state / "actionable") "=" 1*DIGIT)
               SP "c=" cursor SP "->" SP follow-up
ctl-line     = "AH-CTL" SP ts SP ctl-kind [SP "hub=" hub-name] [SP detail] [SP "->" SP follow-up]
hub-name      = 1*(ALPHA / DIGIT / "." / "_" / "-")           ; on source.degraded, source.recovered, scope.narrowed
ctl-kind     = "reconcile" / "feed.gap" / "source.degraded" / "source.recovered"
             / "scope.narrowed"

what         = state "/" reason                 ; an attention state and its reason
             / kind                             ; or a bare event kind (no attention)
state        = "ended" / "executor" / "unknown" / "input" / "provider"
             / "stalled" / "degraded" / "idle" / "ok"
reason       = 1*(ALPHA / DIGIT / "_")
kind         = 1*(ALPHA / DIGIT / "_" / ".")
qkind        = "choice" / "confirm" / "text" / "unrecognized"
severity     = "info" / "warning" / "error"     ; the channel's EventSeverity
sid          = "-" / id                         ; "-" on executor events
alias        = "-" / "?" / "@" 1*(ALPHA / DIGIT / "." / "_" / "-")    ; "?": failed the grammar, § below
exec         = "-" / "?" / 1*(ALPHA / DIGIT / "." / "_" / "-")
id           = 1*(ALPHA / DIGIT / "." / "_" / "-") *(":" 1*(ALPHA / DIGIT / "." / "_" / "-"))
                                                               ; session ids; a colon only between segments, never last,
                                                               ; so the header split at ": " (below) cannot cut an id
qid          = "q" 1*DIGIT "." 1*DIGIT                       ; q<epoch>.<n>, § Acting on events
oid          = "a" 1*DIGIT "." 1*DIGIT                       ; a<epoch>.<n>
idlist       = id *("," id)
cursor       = "c1." entry *("." entry) "~" 8lhex             ; § Events, Cursor; lower-case hex only
entry        = local-entry / hub-entry
local-entry  = "L" 3lhex ":" 12lhex "-" 4lhex                 ; local feed: tag, position, check value
hub-entry    = 3lhex ":" 12lhex "-" 4lhex [ "_" ]            ; hub feed: tag, permuted position, check value;
                                                               ; a trailing "_" marks a before token (a held fold event)
lhex         = DIGIT / %x61-66                               ; 0-9 and a-f; upper-case hex is not a cursor
ts           = 4DIGIT "-" 2DIGIT "-" 2DIGIT "T" 2DIGIT ":" 2DIGIT ":" 2DIGIT "Z"
when         = ts / (2DIGIT ":" 2DIGIT "Z")     ; UTC always; "HH:MMZ" only when on ts's date
label        = *(ALPHA / DIGIT / SP / "." / "_" / ":" / "/" / "-" / "?")
summary      = *(VCHAR / SP / non-ascii)           ; one line, UTF-8, C0 and C1 controls escaped
non-ascii    = %xA0-10FFFF                        ; any Unicode scalar value above the C1 controls (the wire is UTF-8)
follow-up    = *(VCHAR / SP)                      ; everything after the LAST " -> ", ASCII only
detail       = *(VCHAR / SP / non-ascii)           ; substrate-templated, no agent text
```

Parsing notes. A line is split at the **last** arrow token (a space, `->`, a space; the `follow_up` is built from
sanitized ids and fixed templates and never contains one) and its header at the first
colon-and-space outside double quotes (quotes cannot occur inside a label, so they bound it). An
option token is `oid` or `oid:"label"` and has the form `a<epoch>.<n>`, so it cannot be
mistaken for a `name=` field. A time that falls on the same UTC date as the line's `ts`
is written `HH:MMZ`; any other is the full timestamp, always UTC with `Z`, so no zone or
date is ever guessed.

**Shapes** (which parts a kind of line uses):

| Line                                                                                                                                                                                                                | Prefix                        | `what`                                                                           | `sid` `alias` `exec`                                                           | Cursor                                       |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------- | -------------------------------------------------------------------------------- | ------------------------------------------------------------------------------ | -------------------------------------------- |
| Event with an attention state                                                                                                                                                                                       | `AH` (`AH~` `AH=` with `of=`) | `state/reason`                                                                   | the session, its alias, its executor                                           | `c=`                                         |
| Event without one (kinds with no attention: the own-queue kind `session.slow` and its like, the lifecycle kind `session.resumed`, and the journal-and-feed kinds `session.continued` and `session.marked_complete`) | `AH` / `AH~` / `AH=`          | the bare kind                                                                    | as above                                                                       | `c=`                                         |
| Executor event (reader-filtered)                                                                                                                                                                                    | `AH`                          | `executor/<reason>`, `unknown/source_unreachable`, or `executor.recovered`       | `-` `-` the executor; `affects=` and `ids=` cover visible sessions only        | `c=`                                         |
| Journal entry                                                                                                                                                                                                       | `AH`                          | `journal`                                                                        | the journal's owning session, its alias, `-`; follow-up is `read <entry path>` | `c=`                                         |
| `session.hidden`                                                                                                                                                                                                    | `AH`                          | `session.hidden`                                                                 | the session id, `-`, `-`; summary is the fixed text `no longer visible`        | `c=`                                         |
| Attach-output entry (needs a reply)                                                                                                                                                                                 | `AH`                          | `state/reason`                                                                   | as an event                                                                    | `[snapshot]` in place of `c=`                |
| Fold                                                                                                                                                                                                                | `AH fold`                     | `state/reason`                                                                   | `sessions=` and `+K`                                                           | `c=`                                         |
| Attach-output fold                                                                                                                                                                                                  | `AH fold`                     | `state/reason`                                                                   | `sessions=` and `+K`                                                           | `[snapshot]` in place of `c=`                |
| Mid-stream snapshot entry (a session entering the selection)                                                                                                                                                        | `AH`                          | `state/reason`                                                                   | as an event, marker `[entered]`                                                | `c=`                                         |
| `feed.snapshot` begin and end                                                                                                                                                                                       | none                          | JSON control objects only; the line format has no line for them                  | the attach output stands for them, closed by its `snapshot` line               | —                                            |
| Endings count                                                                                                                                                                                                       | `AH ended`                    | —                                                                                | `ids=` when at most 5                                                          | none                                         |
| Snapshot                                                                                                                                                                                                            | `AH-CTL … snapshot`           | —                                                                                | counts per state                                                               | `c=`, the cursor for the whole attach output |
| Other control                                                                                                                                                                                                       | `AH-CTL`                      | `reconcile`, `feed.gap`, `source.degraded`, `source.recovered`, `scope.narrowed` | —                                                                              | none                                         |

**Cursor rules.** Every `AH`, `AH~`, `AH=` and `AH fold` line carries `c=`, the
cursor to resume after that line (§ Events, Cursor). The exceptions are the attach
output's entries and folds, which carry `[snapshot]` in place of `c=`, and the control
lines: `AH ended` and every `AH-CTL` line except `snapshot` carry none, and the
`snapshot` line's `c=` is the cursor for everything printed above it. A session that
enters the selection mid-stream is an ordinary event line with `c=` and the
`[entered]` marker (many of them in one window fold like any burst). A line that supersedes an earlier one is `AH~` (a retraction: the
earlier need is over) or `AH=` (a replacement: it still holds, restated) and names the
earlier line by `of=` (its cursor, or `<session id>/<question id>` or `<session id>/<state>` for an attach-output entry, which printed no cursor); a `late` event carries `[late]`.

A line with a question carries `q=`, its question id, and `opt=`, the options as
`id:"label"`, so the agent answers with `ah session prompt <id> --answer <option id>`.
Labels come from the agent's screen and are therefore external: each is reduced to the
characters `[A-Za-z0-9 ._:/-]` (any other character becomes `?`), cut to 40 characters
and printed in double quotes, so a space cannot split an option and text such as `a1.9:`
inside a label cannot pose as an option id. `[external]` marks a line when its option
labels or its summary came from the agent or its screen. Ids are never cut. A reader
without Drive gets `q=<id> kind=<kind> opts=<N>` and no `opt=` (§ Attention). The
answering command takes the id, never the label.

```text
AH 2026-11-04T11:03:22Z warning input/menu ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE @worker-1 exec-a c=c1.L9d1:00000008f3a2-7b21.a3c:5c0e9a41b7d2-3f9a~4be10c3a q=q1.7 opt=a1.1:"Yes" a1.2:"No" a1.3:"Skip" [external]: waiting on a menu with 3 options -> ah session show ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE
AH~ 2026-11-04T11:04:10Z info input/menu ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE @worker-1 exec-a c=c1.L9d1:00000008f3c0-7bf3.a3c:5c0e9a41b7d9-77e2~4be10c3a of=c1.L9d1:00000008f3a2-7b21.a3c:5c0e9a41b7d2-3f9a~4be10c3a: the menu was answered -> ah session show ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE
AH 2026-11-04T11:05:40Z warning provider/usage_limit ses_01JD8Z4CR1F7A2B9C4D6E8GHJK @worker-2 exec-b c=c1.L9d1:00000008f3b0-7b83.a3c:5c0e9a41b7e4-12c0~4be10c3a resumes_at=14:30Z q=q1.9 opt=a1.5:"Wait for reset" a1.6:"Switch account" [external]: worker-2 hit a usage limit -> ah session show ses_01JD8Z4CR1F7A2B9C4D6E8GHJK
AH 2026-11-04T11:06:10Z warning idle/no_report ses_01JD8Z4CS5K3M7P9Q2R4T6VWXY @worker-3 exec-a c=c1.L9d1:00000008f3b4-7b9f.a3c:5c0e9a41b7f0-0bad~4be10c3a inbox=drafted@11:16Z: worker-3 ended its turn and a draft answer is ready -> ah session report ses_01JD8Z4CS5K3M7P9Q2R4T6VWXY
AH 2026-11-04T11:06:30Z warning degraded/children_lost ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE @worker-1 exec-a c=c1.L9d1:00000008f3b8-7bbb.a3c:5c0e9a41b7f8-5eed~4be10c3a count=2: two background runs died -> ah session tree ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE --observed
AH 2026-11-04T11:07:00Z info session.continued ses_01JD8Z4CT2N6R8V4W1X3Y5Z7MN @worker-1 exec-a c=c1.L9d1:00000008f3be-7be5.a3c:5c0e9a41b801-9a9a~4be10c3a: worker-1 continues ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE -> ah session show ses_01JD8Z4CT2N6R8V4W1X3Y5Z7MN
AH 2026-11-04T11:07:30Z error executor/disk_low - - exec-a c=c1.L9d1:00000008f3c1-7bfa.a3c:5c0e9a41b80a-4d4d~4be10c3a affects=3 ids=ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE,ses_01JD8Z4CS5K3M7P9Q2R4T6VWXY +1: exec-a is low on disk -> ah executor show exec-a
AH 2026-11-04T11:07:45Z info journal ses_01JD8A4CQ7M2X9V5N3T6H8KBWE @main - c=c1.L9d1:00000008f3c2-7c01.a3c:5c0e9a41b80d-2b2b~4be10c3a: campaign note: reviews landed -> read .ah/manager-journal/2026/11/2026-11-04T11-07-40Z-reviews-landed.org
AH 2026-11-04T11:07:50Z info session.hidden ses_01JD8Z4CU9P3Q5S7T1V2W4X6YZ - - c=c1.L9d1:00000008f3c3-7c08.a3c:5c0e9a41b80f-1f1f~d07a2e91: no longer visible -> ah session list --actionable --launched-by @main
AH fold 2026-11-04T11:03:24Z warning provider/usage_limit n=12 sessions=ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE,ses_01JD8Z4CR1F7A2B9C4D6E8GHJK,ses_01JD8Z4CS5K3M7P9Q2R4T6VWXY +9 resumes_at=14:30Z c=c1.L9d1:00000008f3b1-7b8a.a3c:7d21c0e44f08-90ab_~4be10c3a -> ah session list --actionable --launched-by @main
AH-CTL 2026-11-04T11:09:00Z source.degraded hub=main unreachable since 11:08:30Z; local sessions only
AH-CTL 2026-11-04T11:09:50Z source.recovered hub=main reachable again
AH-CTL 2026-11-04T11:10:00Z reconcile visibility changed since the cursor; discard the sessions you hold and rebuild from the set below
AH 2026-11-04T11:10:00Z warning input/menu ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE @worker-1 exec-a [snapshot] q=q1.11 opt=a1.8:"Yes" a1.9:"No" [external]: waiting on a menu with 2 options -> ah session show ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE
AH fold 2026-11-04T11:10:00Z warning provider/usage_limit n=7 sessions=ses_01JD8Z4CR1F7A2B9C4D6E8GHJK,ses_01JD8Z4CS5K3M7P9Q2R4T6VWXY +5 resumes_at=14:30Z [snapshot] -> ah session list --actionable --launched-by @main
AH ended 2026-11-04T11:10:00Z done=3 killed=1 cleared=0 -> ah session list --status ended --launched-by @main
AH-CTL 2026-11-04T11:10:01Z snapshot input=1 provider=7 actionable=8 c=c1.L9d1:00000008f3c4-7c0f.a3c:5c0e9a41b813-6c6c~d07a2e91 -> ah session list --actionable --launched-by @main
AH 2026-11-04T11:12:00Z warning input/menu ses_01JD8Z4CV3R7T9W2X4Y6Z8ABCD @worker-4 exec-b c=c1.L9d1:00000008f3d0-7c63.a3c:5c0e9a41b82a-3e3e~d07a2e91 q=q1.3 opt=a1.1:"Yes" a1.2:"No" [entered] [external]: waiting on a menu with 2 options -> ah session show ses_01JD8Z4CV3R7T9W2X4Y6Z8ABCD
AH~ 2026-11-04T11:13:05Z info input/menu ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE @worker-1 exec-a c=c1.L9d1:00000008f3dc-7cb7.a3c:5c0e9a41b83f-5a5a~d07a2e91 of=ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE/q1.11: the menu was answered -> ah session show ses_01JD8Z4CQ7M2X9V5N3T6H8KBWE
AH-CTL 2026-11-04T11:20:00Z snapshot actionable=0 c=c1.L9d1:00000008f3d8-7c9b.a3c:5c0e9a41b83c-7b7b~d07a2e91 -> ah session list --actionable --launched-by @main
```

(`[snapshot]` entries print before the `AH ended` and snapshot lines of the same
attach output, as in this sequence; the `snapshot` line counts what the entries above
it stand for, one `input` session and the seven `provider` sessions of the fold, eight
actionable in all; the `[entered]` line is a mid-stream event of a session joining the
selection, and the two snapshot lines show a busy and a quiet fleet.)

- The session id and `hub` are printed in full (JSON and line agree) and only if
  they match `[A-Za-z0-9._:-]+` (else the line is dropped and counted in a
  `source.degraded` detail), since `follow_up` is built from them and an agent may
  run it. The cursor uses `[A-Za-z0-9._:~-]` and question and option ids use
  `[A-Za-z0-9._:-]`; a line with a value outside its set is dropped as above.
- `alias` and `executor` are printed only if they match the grammar (else `?`). A
  `summary` produced by the substrate is printed as is; a `trust: external` summary
  (text the agent or its screen produced) makes the line carry `[external]`. Control
  characters are escaped. A line is data, never an instruction. `reason: other`
  carries no free text.
- **Severity** is the channel's `EventSeverity`: `info`, `warning`, `error`
  (`crates/ah-notification-routing/src/agent_event.rs`).
- **The 400-character cap** limits variable text. When a line is over it, in this
  order: the summary is cut to no fewer than 20 characters (marked `…`); then option
  labels are cut evenly down to 8 characters; then labels are dropped and the options
  print as bare ids (`opt=a1.1 a1.2 a1.3`; the agent reads the labels with `ah session
show`). Never cut: ids, the cursor, option ids, `+K` and the `follow_up`. A line whose
  mandatory fields alone exceed 400 prints uncut: the cap protects the agent's tokens
  from prose, not from ids.

### One-liners

| Harness                                           | Command                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code in Agent Harbor                       | Nothing: the bootstrapped monitor covers the sessions it launched. A hand-started `ah agent notifications` of the same scope runs beside it and receives the same events                                                                                                                                                                     |
| Claude Code outside Agent Harbor                  | Monitor tool, `ah agent notifications --launched-by <ALIAS\|ID>`, persistent                                                                                                                                                                                                                                                                 |
| Hook-delivered agents (Codex, Gemini CLI, Cline…) | Nothing: `ah agent notification-hook` drains the same scope as reader `hook:<session>`, and defers to an attached monitor stream of that session by its presence record (fleet notices are a distinct projection added to the hook with a protocol bump, since the drain notice refuses unknown keys; the hook needs the same sandbox route) |
| Any agent with a background-command facility      | Background command `ah agent notifications --launched-by <ALIAS\|ID> --until-event [--since <cursor of the last line read>]`; its exit wakes the agent, which re-runs it with the new last cursor (without `--since` the run returns at once while anything is actionable, § Resumption)                                                     |
| Any agent with a scheduler                        | Each wake: `ah agent notifications --launched-by <ALIAS\|ID> --snapshot`; to follow on without a gap, `--until-event --since <cursor on the snapshot line>`                                                                                                                                                                                  |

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
  actionable. **On a running session it stops the session first** (operator,
  2026-11-05): the stop is that of `ah agent kill` with its usual semantics (the same
  permission check, the same graceful-then-forced sequence, the same `killed` ending),
  and the mark is recorded only once the session has ended. If the stop is refused or
  fails, nothing is marked and the call fails with the stop's own reason (exit 3 for a
  refusal, exit 1 for a failure), so completing never leaves a half-stopped session
  marked. A caller needs both `session.complete` and what stopping the session needs;
  an agent caller is bounded by `allow_session_complete` and by the consent boundary of
  the stop. **`lost` is excluded** (author proposal, D3): `lost` is
  the reconciler's finding that the agent process is gone with no recorded exit
  ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §4), which can be
  wrong, and `complete` tells the reaper the session's work is finished and its
  resources may go, which would expose the uncommitted work of a live but wrongly
  detected session. `complete` is refused while the ending is only `lost` and accepted once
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
    approved default), `none`, or `any`. It is set as an ordinary setting:
    `--allow-session-complete <launched|none|any>` / `AH_ALLOW_SESSION_COMPLETE`, a
    precedence-participating setting.
- **Refusal.** A call that is not allowed fails with a message naming the missing
  category or the boundary flag, exits 3 and changes nothing: the
  session stays actionable and in the standard views. A session the caller may not
  see is "no such session" (exit 1), not a refusal (§ Session visibility). With
  several ids each is handled on its own (§ The command, exit status).
- It records who marked it complete and when, ends the session's attention, takes the
  session out of the standard views and default snapshots at once instead of after
  the view-clearing delay, and emits an informational `session.marked_complete`.
- It destroys nothing, and the session can still be brought back. A
  **continuation** (`resume --agent`) is a new session that leaves the mark on the
  original, which stays marked complete, while the continuation has its own attention. The
  continuation's own end restarts `view_clear_after` and `resource_cleanup_after` for the
  continuation, from that end (§ After a session ends). The mark is cleared by
  `ah session complete --undo` (below). It
  tells the reaper the session's work is finished and its
  resources may go, so the cleanup delay starts from the mark when that is
  earlier than the session's end plus the delay; the reaper
  ([Task-Resource-Management.md](Task-Resource-Management.md) § 4, which already
  publishes cleanup candidates as level-triggered inbox notifications) decides when
  and how, and this spec does not redefine its mechanism.

**Undoing the mark** (operator, 2026-11-05):

```text
ah session complete --undo <SESSION_ID>...
```

- It clears the mark of a session that is marked complete and records who cleared it
  and when. It needs the same permission as setting the mark (`session.complete`, or
  `allow_session_complete` and the grants of the person an agent acts for), and the same
  visibility rule.
- The session's attention returns to what its ending says: an abnormal ending is
  actionable again, a normal one is not. Its end time is unchanged, so the delays run
  from the end again: the session returns to the standard views only if
  `view_clear_after` from the end has not yet passed (otherwise it stays out of the
  default views, as an unmarked ended session would, and is listed with
  `--include-cleared`). A cleanup candidate the reaper published for the mark and has not
  acted on is withdrawn; `resource_cleanup_after` counts from the end again.
- **It is refused once resources were cleaned up** (exit 3, nothing changed, with the
  reason `cleaned_up`): after the reaper has reclaimed the workspace view, branch or other
  working state, the mark's purpose has been served and the state it protected is gone.
  The session can still be continued from its recording (`resume --agent`). A session
  that is not marked is refused the same way with the reason `not_marked`.
- It emits the same informational `session.marked_complete` with the detail `mark=cleared`
  (a set mark has `mark=set`), so no new kind is added. Monitors that retracted the
  ending's line when it was marked do not reprint it; the session reappears in the next
  snapshot with its attention.
- `--undo` takes several ids, handled independently as `complete` does.

Answering a question or menu (`prompt --answer`) is governed in the same way for
agent callers: Drive, intersected with the consent boundary (§ Acting on events, Who
may answer).

Serves: FMON-AREQ14, FMON-AREQ17, FMON-AREQ19, FMON-AREQ20, FMON-AREQ21.

### After a session ends

An ended session passes through three stages, each later than the last (FMON-AREQ17).
The delays are configuration (§ Configuration) and their defaults are open (D3).

| Stage                 | What happens                                                                                                                                                                                                                                                  | Owned by                                                                                       |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| Ended                 | `ended` attention (actionable only for abnormal endings), in the standard views                                                                                                                                                                               | this spec                                                                                      |
| View clearing         | After `view_clear_after` from the end, or at once on `ah session complete` (until `--undo`), the session leaves the default `ah session list`, default snapshots and `--status ended` unless the caller asks (`--all`, or `--status ended --include-cleared`) | this spec                                                                                      |
| Resource cleanup      | After `resource_cleanup_after`, the reaper may reclaim the workspace view, branch and other working state, offered as cleanup candidates                                                                                                                      | [Task-Resource-Management.md](Task-Resource-Management.md) § 4; this spec only names the delay |
| Recording persistence | The AHR recording outlives both. Retention is whatever the recording store's policy says; this spec adds none                                                                                                                                                 | the recording store (assumption: no spec for AHR recording retention was found; see D3)        |

**Resurrection.** Two verbs with two meanings, as
[CLI/session.md](CLI/session.md#ah-session-resume) defines them:

- **In place.** `ah session resume <SESSION_ID>` without `--agent` resumes a paused
  or dormant session: the **same** session id, the `SessionResumed` lifecycle event of
  [Session-Lifecycle.md](Session-Lifecycle.md), which the workspace feed already
  mirrors as `session.resumed`. The monitor reuses that name deliberately (an
  informational kind in the `attention` focus: the session is live again), keyed like
  every event by the origin's queue, epoch and id, with the deliverer in its detail.
  It re-enters snapshots with the current attention (a session cannot be marked complete
  before it has ended, so there is no mark to clear).
  Neither CLI/session.md nor Session-Lifecycle.md says whether a session in a terminal
  `ended` state is resumable in place (Dormant covers "after the agent exits"); this
  spec assumes an `ended` session with a recording is brought back by continuation,
  and treats in-place resume as the paused and dormant case (D3).
- **Continuation.** `ah session resume <SESSION_ID> --agent …` registers a **new
  session with a fresh id** whose `continuesFrom` is the original
  (`POST /api/v1/sessions/{id}/continuations`). The original stays ended, and stays
  marked complete if it was. A monitor sees the continuation join its selection:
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
abnormal and not marked complete, attached monitors get an `AH~` retraction of the ending's
line (`of=` its cursor, or `<session id>/ended` when the monitor saw that ending only in an attach-output entry; reason `cleared`), and the clearing is counted as `cleared=<N>`
in the `AH ended` line of the next attach that carries a cursor (§ Snapshot). A
normally ended session was never actionable and clears without a line. A reader that
attaches later without a cursor learns of abnormal endings older than the window from
nobody, which § Snapshot states; that is the price of keeping no store of results
(FMON-AREQ15).

Serves: FMON-AREQ17.

### Acting on events

Every line carries the session's full id and executor; session commands on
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
or `provider` with `menu: true`), the session's recorder parks the question and the daemon on the session's executor stores a
_question record_. **It is the extension of the recorder pipe's `ParkedQuestion`**
(§ Dependency below), not a second system. The record holds: a question id, the
session epoch, the option ids it offers with their labels, the fingerprint of the
screen-model region it was derived from (the prompt text **including its subject**,
the command, file or tool the question is about, and the option list; not the
highlighted row), the agent TUI kind and version, a kind (`choice`, `confirm`,
`text`, or `unrecognized` when the TUI shows no option list the recognizer
understands, which includes a multi-select menu in the first slice) and a
**state**: `open`, `sending` or `closed`, with `closed_by` (below). The monitor line
shows the options as software-issued ids (§ Line format), for example
`q=q1.7 opt=a1.1:"Yes" a1.2:"No" a1.3:"Skip"`. Question and option ids are opaque to the agent and carry the
session's **epoch**: a question id is `q<epoch>.<n>` and an option id `a<epoch>.<n>`
(`q1.7`, `a1.2`), with `<n>` from a per-epoch counter that starts at 1 and is
persisted in the daemon database with the session record. Because the epoch only
increases (§ Events, Epoch) and is part of the id, a hub registration (a move to another
executor, or a re-registration) starts ids in a different namespace, and a restart while
the hub is unreachable **continues the current epoch and the persisted counter**, so
neither can reissue an id an agent still holds, whatever the hub had learned of the old
counter (a counter handed over through the hub could not promise that: the local feed
shows a question before the hub has it, and an executor that dies in between leaves the
hub behind). An id from an
older epoch is refused as `stale_question`, and `a1.2` names that option of that
question and no other: **an id is itself the staleness check**, and a stale one cannot
name a live option. A free-text field is offered as an option too, with the fixed
substrate label `text` (`a1.4:"text"`, so no screen text enters the option list),
answered with `--answer a1.4 --text "..."`.
The public part of the record travels with the attention
state: ids and kind to every reader who may see the session, labels only to readers
who hold Drive, and attached at delivery (§ Attention, Where labels live). The
fingerprint stays on the executor, and the recorder, which does the verifying against its
own screen model, never trusts the hub's relayed copy.

**One instance, continuously open.** A record names one _instance_ of a question, not
a text. The daemon tracks the question from the recorded PTY stream and ends the record
at the first redraw in which the menu is absent (answered, dismissed or replaced), so
an identical-looking question that appears later is a **new instance with a new
question id and new option ids**, and a slow monitor's old id can never match it even
though the text is the same. If two instances cannot be told apart on the screen (the
menu was never seen to close), the older record is superseded and an answer by its
ids is refused as `stale_question`: it fails closed.

**Lifetime and states.** The option counter and the records live in the daemon
database with the session record. A record is `open` while its instance is open on
the screen. **Before the first key** of an answer the daemon writes, durably and
before it presses anything, the state `sending` with the caller, the option id and a
digest of any text (the digest, not the text, which may be secret); when the last key
is confirmed the record is `closed` with `closed_by: us`. A record also closes when
the recorded PTY stream shows the instance gone while nobody here was sending:
`closed_by: other` if the daemon saw input from another writer during the instance (a
person's `attach` input, another prompt path), else `closed_by: unknown` (the agent
itself dismissed or replaced the question). **The chosen option is recorded only when
`closed_by` is `us`.** A closed record is kept for `answer_grace` (default 10 minutes,
author proposal, D7) after it closes, for the idempotent replies below, and after that
an id is refused as `stale_question` ("expired" means beyond the grace, not a separate
error). Records are bounded by the grace and never outlive the session record. **A
daemon that restarts while a record is `sending` never resends.** It reads the screen:
if the question is gone the record closes as `closed_by: unknown` (the keys may or may
not have landed); if the question is still open the call is refused as `interrupted`
with the current record, because some keys may already be typed and the agent should
decide again on the live question.

**Failures while `sending`, short of a restart** (author proposal, D7). The state
never stays `sending` after a failure: it is left before the reply is written, so a
record is `sending` only while a sequence runs or the daemon died (the restart rule
above). The sequence stops at the first failed verification (step 3 before the first
key, step 5 between keys, or the landing check after the last) and the record takes
the state the live screen shows:

- _The same instance is still open_ (its fingerprint verifies; this includes
  `not_landed` after the last key and an `unsettled` screen that then settles): the
  record returns to `open` and keeps the list of keys already sent on it
  (`keys_sent`), which the reply carries. The daemon presses nothing again by itself;
  a later `--answer` navigates from the live highlight, so a retry is safe whatever
  the keys already moved.
- _The instance is gone after the last key_ (the menu closed once the final key
  was sent): that is the success case of step 5, `closed_by: us`, exit 0, with no settle
  required.
- _The instance is gone before the last key_ (the menu closed between keys, perhaps by
  one of our keys or by someone else): the record closes `closed_by: unknown` when no
  other writer was seen, else `other`; the reply is `no_question` and carries the keys
  sent. It does not claim any key chose the intended option.
- _A different question is on screen_: the old record closes as `unknown`, a new
  record opens as a new instance with new ids, and the reply carries it.
- _The screen never settles_ within the bound: the sequence stops, the record stays
  `open` if its instance was last seen open, and the reply is `unsettled` with the keys
  sent.

Every such reply exits 3 (§ The command, exit status).

**Answering.** The agent gives one option id (`--answer`), plus `--text` for a
free-text option. It does not give a question id, a screen position, or keys. The
executor's daemon resolves the id and relays the request to the session's **recorder**,
which owns the screen model and the PTY writer and runs steps 2 to 5 (the id may be
answered from any executor through the hub, as for every action in § Acting on events):

1. **Resolves the id** to the stored record. An unknown, expired or superseded id is
   refused as `stale_question`; the reply carries the current record.
2. **Takes the session's terminal-input lock**, held by the recorder. Every writer of
   the PTY takes the same lock because the recorder owns the one PTY writer: this
   command, a person's `attach` input (the daemon's `InjectInput` frame, which the
   recorder takes under the lock) and the other prompt paths. A person's keystroke that arrives while a
   sequence holds the lock waits behind it, and one that arrived earlier changed the
   screen, which the next step sees. Under the lock the daemon first processes the PTY
   output it already received.
3. **Re-verifies the remembered question** against the recorder's live screen model: the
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
   recognizer, same section). **The landing check passes on the menu being absent,
   without waiting for the screen to settle.** Right after an approval the agent
   usually streams output, so a settle requirement would report an answer that landed
   as `unsettled`; a menu that is gone after the last key is the success case, and the
   record closes `closed_by: us` (a retry then gets `already_answered`, step 7). The
   settle rule of step 3 applies before keys, not after the last one.
6. **Fails closed and tells the agent.** On any mismatch (`stale_question`,
   `no_question`, `unsettled`, `no_such_option`, `not_landed`, `interrupted`) it sends nothing
   further and replies with the keys already sent (if any) and the **current**
   question record in the monitor's line format, with its new ids, so the agent can
   adapt. The command exits 3 (§ The command, exit status). There is no retry and no
   `--force`.
7. **Is idempotent for a repeated id, and only for ours.** `already_answered`
   (exit 0, nothing sent) requires a record `closed_by: us` **and** the same option id
   **and**, for a free-text option, the same text digest. A different option or text
   on a record we closed is refused and names the recorded answer. A record
   `closed_by: other` or `unknown` is never `already_answered`: the call is refused as
   `stale_question` with the current record (or `no_question` when nothing is open), and
   does not say what was chosen, since this daemon did not choose it and a person's
   answer is not echoed to an agent. A retry after a lost reply therefore cannot press
   a key twice, and an agent is never told its answer is in place when someone else's
   is. **Two callers** answering one question (two monitors' agents, or an agent and a
   person) are serialized by the input lock: the first answer wins and sends its keys;
   the second gets the reply above and sends none.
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
further if the field differs). **A retry after a partly typed field** starts with a
clear-field step: before typing, the adapter clears the field with the TUI's own
clear gesture (select-all and delete, or the line-kill key, per adapter) and checks
from the screen model that the field is empty, so text is never typed twice into the
same field. An adapter that cannot clear its field does not retry: the call is refused
as `not_landed` with `keys_sent`, naming that a person must clear it (author proposal,
D7).

**Who may answer.** A human needs Drive, `task.steer` for the session's project per
[Session-Sharing.md](Session-Sharing.md). An **agent** caller (a capability-token or
`AH_SESSION_ID` caller) needs Drive **and** the consent boundary that governs
answering for the Manager, `allow_answer_blocking` (the mandate's `questions` or
`permissions`,
[Agent-Question-Automation.md](Agent-Question-Automation.md#mapping-onto-consentboundary)),
the effective permission being the intersection, exactly as for `complete`. Under a
mandate of `none` ([Manager-Agent.md → The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule))
a manager therefore cannot approve a worker's permission prompt through `--answer`. A `login_prompt` is never answered by an agent caller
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
travels to the executor on the daemon channel (§ Architecture, step 2) and from that
executor's daemon to the session's recorder over the recorder's control link (Dependency,
below), where the verification runs.

**Dependency: the recorder's pipe is the control point; reuse it, do not build a
second one.** What exists, read in the code. Two pipes share the same pure functions
(`recognize`, `drive`, `QuestionDriver::confirm_landed` in
`crates/ah-scenario-format/src/agent_question/tui.rs`, and `recognize_from_bytes`,
`ParkedQuestion` and `answer_to_question_spec` in
`crates/ah-agents/src/native_tui_question.rs`):

- **`RecorderQuestionPipe`** (`crates/ah-tui/src/native_tui_question_pipe.rs`) is the
  production one. `ah agent record` is the native-TUI control point: it wraps the
  agent command under a PTY **it owns**, observes the terminal output through vt100
  at the PTY's real geometry, holds the shared PTY writer, and
  (`crates/ah-tui/src/record.rs`, where `question_pipe` is built from
  `question_agent_from_software` of
  `crates/ah-scenario-format/src/agent_question/launch.rs`) enables the pipe for every agent that has a native-TUI
  recognizer. It detects on the settled screen, parks the question, answers
  unattended under `--native-tui-auto-answer` or through `deliver_answer` for a
  person, injects the keystrokes through the PTY writer and confirms on the re-read
  screen with `confirm_landed`. It reaches the daemon through the recorder's control
  link (`crates/ah-tui/src/recorder_control_link.rs`), over which the daemon sends
  `InjectInput` and `Signal` frames (a person's `attach` input arrives this way).
- **`PtyRunningAgent`** (`crates/ah-agents/src/pty_running_agent.rs`) runs the same
  pipe for runner-launched agents behind `with_question_agent`, exercised by
  `crates/ah-agents/tests/native_tui_question_pipe.rs`. **No production code calls
  `with_question_agent`**, so this one is inert in production; the recorder's is not.

The status paragraph of [Agent-Question-Automation.md](Agent-Question-Automation.md)
§ Status & Known Gaps, which says the runner does not emulate a screen or inject
keystrokes, is stale against this code (a correction that belongs to that spec, not
made here). The consequence for this spec: **the vt100 model, the fingerprint and the
single PTY writer live in the recorder, so the input lock and the verification of
steps 2, 3 and 5 live there too**, not in the daemon. The daemon persists the question
records and the option counter (it holds the session record), mints the ids, relays an
answer request to the recorder over the control link, and writes the `sending` mark
before it does. What this spec adds:

- the **question record extends `ParkedQuestion`**: the question and option ids, the
  epoch, a fingerprint that includes the subject, instance tracking from the PTY
  stream, the `open`/`sending`/`closed` state and the persisted counter; the recorder
  holds the live part (fingerprint, instance) and the daemon the durable part;
- a **verified answer request** on the control link. Today `InjectInput` writes raw
  bytes to the PTY with none of the pipe's verification, and so it would bypass the
  lock if it were also the way an answer travels; the answer request carries the
  question id and option id, the recorder resolves it against its own record, runs
  steps 2, 3 and 5, and replies with the result and the keys sent. A person's attach
  input (`InjectInput`) takes the same recorder lock, so it waits behind a sequence;
  if the control link is cut between two keys the recorder stops sending and, on
  reconnect, reports the live question, which the daemon turns into `interrupted`;
- an **incremental driver**. Today `drive` returns the whole `Vec<Keystroke>` and
  `inject_answer` writes it with one `write_pty`, then waits for the next settle. Step 5
  (re-verify before every key, send the next only after the screen settles) needs a
  driver that yields one key at a time under the lock. This is a dependency on the
  question-automation spec, not something to patch around here;
- the **option id to answer mapping**: today the answer is a label
  (`answer_to_question_spec`, `target_labels`); the record resolves an option id to
  its label before it calls the driver;
- for the runner path, enabling `PtyRunningAgent`'s pipe in production
  (`with_question_agent`), which is the M12 deliverable for that path, with per-agent
  coverage M13 and real-agent E2E M14.

This answering path covers the agents the recorder's pipe supports. A session whose
agent has no native-TUI recognizer, or that is not recorded by `ah agent record`, has no
record and no `--answer` (the line shows no `q=`).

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
answer_grace   = "10m"   # how long a closed question record is kept for idempotence
delivery_stall = "5m"    # a monitor whose delivery position stands still this long stops pinning the note's minimum
dedup_horizon  = "1h"    # multi-hub readers only: a dedup key older than this is dropped; a later duplicate may repeat
shown_max      = 10000   # sessions a monitor remembers having shown; past it the monitor reconciles
instance_gc    = "10m"   # a monitor instance whose heartbeat is stale this long has its presence rows removed
view_clear_after       = "24h"      # ended sessions leave the default views after this
```

`resource_cleanup_after` (default `7d`, an author proposal) is the reaper's delay after an
end. It is named here only because this spec proposes the figure; it is read from the
reaper's configuration ([Task-Resource-Management.md](Task-Resource-Management.md)), not
from `[monitor]`.

There is no retention setting (FMON-AREQ15). The answering-timeline knobs
(`time-to-prepare-draft`, `time-to-answer`, `auto-draft`, `auto-answer`) belong to
[Agent-Question-Automation.md](Agent-Question-Automation.md) and are not repeated.

### Dependencies and amendments

Depends on, without duplicating: the hub carrying every running session with its
executor and a display name
([issue](../issues/2026-10-27-a-session-launched-directly-on-a-fleet-host-never-reaches-the-fleet-hub.org),
[issue](../issues/2026-11-02-a-direct-session-on-the-hub-has-no-label-without-description-and-no-branch-or-commit.org)
and the hub-session-identity work); session handles
([CLI/session.md](CLI/session.md#planned-changes-session-names-descriptions-and-questions))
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

**Pending amendments** (not yet made, each needed before implementation; the amendments to the team ACL specs, the migration spec, Fleet-Observability.md and `CLI/inbox.md` were made on 2026-11-05 and are listed under "Amendments made" below): REST
`/api/v1/feed/*` in `REST-Service/API.md`; the recorded launcher session id (and the
alias successor of a rolling restart, [Manager-Agent.md](Manager-Agent.md)
FM-AREQ24) on the session registration and the REST session object; a daemon-channel
request for the verified key send, beside the requests of Auto-Daemonization item 6;
the widened list of what a hub learns in that item (the spec says "server") (resource ids, launcher id,
incognito flag; § Architecture, step 2); the capability-token route in
`Sensitive-Data-Sources.md`; per-instance monitor presence rows in the channel spec (a heartbeat per
monitor, withdrawn per monitor; the proxy bootstrap reads "any row fresh"); the full synopsis of `ah agent notifications` in the channel
spec; the hook protocol bump; new kinds in the Triggers table's immediate list; four
amendments to the team ACL specs, made 2026-11-05: [Organizational-Context.md](Organizational-Context.md)
(§ Request categories gains `session.observe` and `session.complete`; § Consent-boundary
mapping gains a row for `session.complete` and marks `session.observe` read-only and
not boundary-gated; § `org` configuration schema gains the `data_sources` scope key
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

Further pending amendments from the reviews of 2026-11-04 and 2026-11-05:
per-instance `monitor:<instance>` and `monitor-delivered:<instance>` rows, with the
note skipping at the minimum over live instances (channel spec); the kinds
`session.continued` and `session.resumed` in the channel spec's kind list and in the
Triggers table of [Manager-Agent.md](Manager-Agent.md) (the table itself is untouched
by this draft); the hub's visibility-generation counters (bumped only when a visibility decision or a
selection flips, appended to the feed as ordered `visibility.flip` markers that carry a
hashed counter per scope and go to old and new members, folded by the reader's daemon
into the cursor's `<g>`), permuted feed positions with a 16-bit check value under one
master key per feed with domain-separated labels (`fmon/pos`, `fmon/bef`, `fmon/chk`,
`fmon/gen`, `fmon/tag`), a `before` string under its own label beside every hub
event's `pos`, positions assigned in commit order and served up to a committed
watermark, a tagged local feed position with its own check value, a random 64-bit `eid`
stamped by the origin on every event, the local feed's
serving of the own queue and its own `visibility.flip` markers, ingest dedup
(`accepted_through` per queue, committed with the event and its attention level in one
transaction, and persisted with the visibility counters) at the hub (`REST-Service/API.md` feed
endpoints, and the daemon); an outbox row that carries an event and its attention level;
the executor journal as a queue per `(executor, source)`; the epoch held by the origin and floored by the hub, with
the hub accepting a routine re-registration of the current registrant at its current
epoch, rejecting an epoch below the highest it has accepted, and rejecting any
registration of an existing session id other than by the current registrant (daemon
instance and device) or an authenticated executor migration, and accepting old-epoch
events from the registrant that held the epoch; and the epoch carried in question and option ids (no counter hand-over);
**an amendment of [Session-Leadership-Migration.md](Session-Leadership-Migration.md)** (made 2026-11-05, § Notification feed and registration),
which before it says nothing of the hub's notification feed and is **not** an existing
mechanism for what this spec needs: its steps 1–3 flush the AHR recording and keep the
session id, resuming it `Dormant` on the target, and its word "fence" means the
filesystem snapshot fence. The amendment: the server marks a pending migration of the
session when the requesting principal asks (step 2); the target daemon's registration of
the session id, presented with that mark, is the move (step 6); the hub supersedes the
old registrant, sends it `superseded`, and does so at step 3, when the local agent exits;
the notification outbox drains to the hub and blocks until acknowledged in step 1 beside
the AHR flush; the old executor's queue and attention journal stay there as history and
the target starts its journal under the new epoch; and the hub-side term is _supersede_,
so it does not collide with the snapshot fence; a daemon
channel for secondary daemons, since Auto-Daemonization item 6 gives it to the primary
daemon only; a request type on the recorder's control link (`crates/ah-tui/src/recorder_control_link.rs`)
for a verified answer, since today the link carries `InjectInput` and `Signal` frames
that reach the PTY without the question pipe's verification (§ Acting on events,
Dependency); recording a successor and re-pointing an alias
bumping the generation of the scope of the sessions they move (Manager-Agent.md
FM-AREQ24);
copying `launched_by` to a continuation and recording
`resumed_by` at registration, and a live continuation holding its original's workspace
against the reaper ([CLI/session.md](CLI/session.md#ah-session-resume),
[Task-Resource-Management.md](Task-Resource-Management.md)); the label rule for
question records on the REST session object (labels only for Drive, attached at
delivery); the consent-boundary mapping row for `session.complete` and a read-only
note for `session.observe` (§ Session visibility); and the corrected status paragraph
of [Agent-Question-Automation.md](Agent-Question-Automation.md) § Status & Known Gaps
(§ Acting on events, Dependency); and the alignment with
[Fleet-Observability.md](Fleet-Observability.md) (D16): `executor.unreachable` and
`executor.recovered` derived from the executor presence state of FOBS-AREQ11 for an
enrolled executor and from the "last heard" and reverse stream of FOBS-AREQ10 for a
direct daemon, which needs those two requirements to name the transition source, to define "last
heard" per origin device rather than per session, and the threshold (the threshold is
theirs to set), and the event relay's state under
`event_relay` in `ah sessions show --json` (not `relay`, which FOBS uses for the live
recorder). The `ah sessions` rename of that spec is not made here (this spec writes `ah session`
until it lands); the `--server <NAME|URL>` of [CLI/inbox.md](CLI/inbox.md) was renamed
`--hub <NAME>` there on 2026-11-05. The hub's lifetime for the relayed events (D17) is
confirmed by the operator as the lifetime of the session record and recording; the spec
that owns that lifetime is not named and is a stated gap.

Amendments made on 2026-11-05 (operator-approved, all minimal and marked draft with the
specs they amend): [Organizational-Context.md](Organizational-Context.md) (the reviewer role
example with `data_sources`, the categories `session.observe` and `session.complete`, the
`data_sources` scope key, two consent-boundary rows), [Manager-Agent.md](Manager-Agent.md)
(§ The consent boundary: `allow_session_complete`), [Session-Sharing.md](Session-Sharing.md)
(§ Access Control, Baseline: observation is a weaker grant than Drive),
[Organizations-and-Teams.md](Organizations-and-Teams.md) (§ Membership and Access: the
viewer-or-above gate), [Session-Leadership-Migration.md](Session-Leadership-Migration.md)
(§ Notification feed and registration), [Fleet-Observability.md](Fleet-Observability.md)
(FOBS-AREQ10 and FOBS-AREQ11: the executor transition source, "last heard" per origin
device, and the threshold left unset; the D1 row reads `ah hubs`) and
[CLI/inbox.md](CLI/inbox.md) (`--server` to `--hub`). Not made: the amendments listed above
as pending, the Agent-Question-Automation.md status paragraph and Auto-Daemonization.

Amendments made with this draft, all marked draft: the channel spec (many-session
form; new kinds; delivery to a launcher on another executor is by the feed, since a
queue lives in one executor's database; the campaign-manager wording at the
`session.awaiting_input` paragraph), `CLI/session.md` (selectors, `attention`,
`complete`, `prompt --answer`, `--incognito`), `CLI/inbox.md` (selectors),
`Manager-Agent.md` (FM-AREQ16, a sentence under the Triggers table, and the successor
note at the rolling restart; the Triggers table itself is not amended),
`Encrypted-Chat-History-Database.md` and the other specs that named `ah ask
--incognito` (renamed `--private`).

## Cursor and delivery machinery: what it buys, what a simpler design would give up, recommendation

This section stands on its own. It is written so the operator can choose between keeping
the cursor and delivery machinery of § Events and § Architecture, and cutting it. Nine
review rounds found most of their remaining problems here, which is evidence of its cost.

**The job.** A monitor can die, be restarted by its harness, or be started by an agent
that wakes on a timer and cannot hold a process. The agent must not lose anything that
needs it, must not see what it may not see, and must pay few tokens. The events come
from many executors through a hub, sometimes through two hubs, and who may see what
changes while the monitor is away.

**What each mechanism buys.**

| Mechanism                                                                                   | Requirement it serves          | What the simpler alternative reintroduces                                                                                                                                                                                                            |
| ------------------------------------------------------------------------------------------- | ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Compact cursor `c=` on every line, `--since <cursor>`                                       | FMON-AREQ4, operator-confirmed | A restart either replays the whole retained history or skips what happened while the monitor was down; an `--until-event` re-arm loses the events between two runs                                                                                   |
| Positions assigned in commit order, served up to a committed watermark                      | FMON-AREQ4                     | A cursor can pass a lower position that had not yet committed, so an event is skipped on resume                                                                                                                                                      |
| Fold-buffer rule (a line's cursor never passes the oldest held event) with a `before` token | FMON-AREQ4, FMON-AREQ8         | Folding saves tokens, but a crash inside a fold window skips the held events                                                                                                                                                                         |
| `before` tokens under their own label                                                       | FMON-AREQ12                    | Reusing the position permutation lets a reader chain adjacent events and so estimate the event rate of sessions it cannot see                                                                                                                        |
| Permuted hub positions                                                                      | FMON-AREQ12                    | A plain global `seq` hands every reader the event rate of the whole hub                                                                                                                                                                              |
| 16-bit check value on every entry                                                           | FMON-AREQ4                     | A cursor mangled by an agent that copies text resumes silently at the wrong position                                                                                                                                                                 |
| Visibility generation `<g>`, `visibility.flip` markers, applied-only rule                   | FMON-AREQ4, FMON-AREQ12        | A reader that gained or lost sight of sessions while away (a grant added, a session turned incognito, a manager's successor recorded) resumes from a cursor and never learns; a pending question stays unseen or a hidden session stays in its model |
| Atomic snapshot (position, generation and level in one read)                                | FMON-AREQ4, FMON-AREQ12        | A flip between the evaluation and the cursor shows a session twice, or loses its pending question                                                                                                                                                    |
| Shown-set in the monitor                                                                    | FMON-AREQ12                    | A marker delivered twice (a reconnect, two monitors) re-prints `[entered]` and `session.hidden`                                                                                                                                                      |
| Hub ingest dedup (`accepted_through`), one commit with the level                            | FMON-AREQ4                     | A resend after a lost acknowledgement repeats an event; an event can commit without its attention level, so a snapshot says `ok` for a question the cursor has passed                                                                                |
| `eid`                                                                                       | FMON-AREQ4, FMON-AREQ12        | Either the launcher's session id and event count are shown to readers who may not see it, or a session routed to two hubs prints twice                                                                                                               |
| Epoch in event keys and in question and option ids                                          | FMON-AREQ4, FMON-AREQ6         | After a restart or a move an id an agent still holds names a different option of a different question                                                                                                                                                |

**Simpler designs, and exactly what each gives up.**

- **Option A, as specified** (the target). Everything in the table.
- **Option C, A without the visibility generation on resume.** A resume with a cursor
  always prints the attach output (the actionable set, the `AH ended` line and the
  snapshot line) as if visibility had changed, and continues from the snapshot's cursor.
  This removes `<g>`, the hashed counters, the scope tags, the reader daemon's `cur` key
  and the applied-generation rule, and makes the snapshot atomic with the position only.
  A running monitor still needs a way to learn of a flip (the hub can re-send the
  affected sessions' levels to that connection and the shown-set turns them into
  `[entered]` and `session.hidden`), so flip markers, the shown-set and the atomic
  snapshot all stay for running monitors; only the cursor's last field goes.
  _Gives up (as defined here):_ a quiet resume **and the events between the old cursor and
  the snapshot.** Because the resume continues from the snapshot's cursor, what happened
  in the interval and has already stopped needing action is not replayed: an answered
  `input`, `info` events, journal entries and the identity of a normal ending. That is
  the same loss as Option D, limited to the interval of a resume. Every re-arm of an
  `--until-event` loop also pays the attach output again (usually one snapshot line when
  the fleet is quiet, the whole folded set when it is not).
- **Option C′, C plus a replay from the old cursor.** A resume prints the attach output
  and then replays the events after the old cursor, evaluated under the current rules (as
  Option A already replays). This keeps exact event continuation, which is what the
  operator confirmed, and still removes `<g>` and its machinery. _Costs:_ the replay must
  not print events the attach output already covers (the shown-set and `eid` do that),
  and a reader who lost access in the interval needs the replay filtered so that it
  names nothing it may no longer see; a reader who gained access gets no pre-grant
  history, as in Option A. The preface and the replay together cost more tokens on a
  re-arm than Option A's quiet resume.
- **Option D, level only, no cursors beyond the own queue.** `--since` stays the
  own-queue event id it is today. Every attach prints the actionable set, the `AH ended`
  count and the snapshot line; events stream after it. Positions need not be visible to a
  client at all, so permuted positions, `before` tokens, the check value, the generation,
  the flip markers on resume and the committed-watermark rule disappear; the hub ingest
  dedup, the epoch in ids, the `eid` (for redaction) and the shown-set stay. _Gives up:_
  exact continuation. After a restart nothing is replayed, so an edge that already stopped
  needing action is gone: a worker that went `input` and was answered while the monitor was
  down, every `info` event and journal entry, and the identity of a normal ending (only
  the `AH ended` count of the view-clearing window remains). FMON-AREQ4 then holds for what
  still needs action, not for edges, and an `--until-event` loop that wakes an agent on each
  exit pays the preface on every run. It also contradicts the operator's confirmation that
  `--since <cursor>` is good.

**Decision (operator, 2026-11-05): Option A, delivered in the slice order below; the
known issues stay listed as work to resolve during the slices (D20).**

**Recommendation.** Keep Option A as the specified target, and **deliver it in slices so
the costly parts are built only when they pay**: first the local feed with its cursor
(the tagged `L` entry with its check value, no hub), which covers the single-executor
case and the harness that restarts its monitor; then the hub feed with permuted
positions, the check value, `before` tokens and ingest dedup, which a fleet needs. The
visibility generation and flip markers **cannot be deferred to a last slice**: `<g>` also
moves on team-membership changes, on a session turning incognito (FMON-AREQ16), on a
successor or alias re-point (the rolling-restart re-arm, test 26d) and on key rotation,
none of which needs per-session access rules. Deferring it costs FMON-AREQ16
incognito-on-resume and the rolling-restart re-arm, and a rotation then has to force a
reconcile by another route. So the corrected order is: local cursor; hub feed; then the
generation together with the first release that has team membership, incognito sessions
or a manager successor, which is the first multi-user hub. If the operator wants fewer
moving parts, cut to **Option C′**, not C: C′ keeps exact event continuation, which is
what the operator confirmed, and costs tokens on a re-arm, not correctness. Plain C
silently loses edges in the resume interval, so it is not recommended. Option D is not
recommended either: it trades the no-event-lost guarantee for a smaller implementation,
and the reviews found the hardest problems in the visibility part that C′ removes from
the resume path.

## Known issues after review round 10

These are **known and unresolved.** The tenth fresh adversarial review found 0 high and
8 medium problems, all design-level, and the review cap set for this draft was reached,
so none of them is fixed here. The operator decides between simplifying the machinery
(see the section above) and continuing review rounds (D20). Each item gives its location,
a scenario and the reviewer's suggested fix.

**Medium (design-level, unfixed)**

1. **Empty shown-set after a cursor resume** (§ Snapshot "The shown-set", § Resumption).
   A process resumed with `--since` and no `reconcile` starts with an empty shown-set, which
   is every `--until-event --since` re-arm. A later loss flip prints `session.hidden` only
   for a session "in it", so nothing is printed, yet the `hc` counts as applied and the next
   cursor carries the new `<g>` and never reconciles: the agent keeps a session it can no
   longer see. In the other direction a gain flip treats every visible actionable session as
   new and floods `[entered]`, the re-arm loop the design set out to avoid. _Fix:_ seed the
   shown-set from the attach snapshot on every resume; or treat an unseeded monitor as unable
   to apply flips and leave `<g>` at the cursor's value so the next resume reconciles; or
   have the hub compute the per-reader loss and gain difference.
2. **Outbox overflow can leave a stale level at the hub** (§ Architecture steps 2-3,
   § Snapshot). Overflow drops "the oldest non-actionable rows", and the rows that return a
   session to `ok` are exactly the non-actionable ones. If such a row is the last for its
   session, the hub keeps `input` forever and a `feed.gap` snapshot is built from that stale
   level. The claim "correct even when the events behind it are gone" fails, only a hub
   restore resends levels, and no outbox bound is set in `[monitor]` and no overflow test
   exists. _Fix:_ after any overflow enqueue a level-only upsert per affected session, define
   the bound, add a test.
3. **A restored or recreated daemon database can silently reuse ids** (§ Events "Epoch" and
   "Dedup", the executor journal). A daemon restored from backup presents its current epoch,
   which is not below the hub's, so it is accepted unchanged; it reissues ids at or below
   `accepted_through` for different events, the hub drops them as resends and acknowledges
   them, and `q`/`a` ids repeat. The executor journal has no registration or floor handshake
   at all. _Fix:_ registration carries each queue's next id and the hub answers with a floor
   when `next_id <= accepted_through`; the executor journal gets its own epoch handshake.
4. **The pending migration amendment can strand a session** (§ Dependencies,
   Session-Leadership-Migration.md). Supersession happens at step 3, when the local agent
   exits, but the target registers at step 6. A failure in between (no target provisioned)
   leaves no current registrant: the old one is superseded and never retries, an in-place
   resume is refused as `session_exists`, and the old executor's `Dormant` registration and
   level are rejected, so the session cannot be observed. _Fix:_ supersede atomically with the
   target's registration at step 6, or give the old registrant a migration-abort
   re-registration.
5. **Recorder-based answering: instance identity is only a fingerprint** (§ Acting on events
   "One instance", steps 1-3, "Dependency"). One passage says the daemon tracks the question
   from the recorded PTY stream and ends the record; another says the recorder holds the live
   part and the instance. In step 3 only "same fingerprint, same TUI, named option" is
   verified, so identical text that reappears as a new instance, while the daemon's record is
   still `open`, passes the recorder's fingerprint check and the keys go to the new instance.
   _Fix:_ an instance token minted at the recorder, carried in the daemon's record and in the
   answer request, compared by the recorder in addition to the fingerprint.
6. **Option C was described wrongly** (§ Cursor and delivery machinery). It claimed exact event
   continuation although it prints a fresh attach output and continues from the snapshot's
   cursor, which loses the edges in the interval. _Partly addressed:_ the section above now
   says so and defines C′; whether C′ is acceptable is the operator's decision.
7. **The slicing advice was unsound** (same section). It said `<g>` never moves without
   access rules, but it also moves on team membership, incognito flips, successor and alias
   re-points and key rotation. _Partly addressed:_ the corrected order is in the
   recommendation above. Also still open: the claim that rotation keeps the previous master
   valid for positions, `before` tokens and check values for one generation is moot, because
   every rotation also forces a reconcile that discards the position (low item 15).
8. **Stale text in Agent-Notification-Channel.md** (the many-session paragraph) still named
   a per-reader surrogate. _Fixed in this change:_ it now says the reader gets the event's
   random `eid` and no queue, epoch or id.

**Low findings and nits (all unfixed)**

9. After a migration, hub-copy exclusion is by the session's current registrant, so on the
   old executor the hub's late-drained copies of its own epoch are not excluded and a
   single-hub monitor prints the event twice from the local and hub feeds with different
   `c=`. Exclude by event origin; use the current registrant only for levels.
10. The `eid` dedup bound produces a `feed.gap` instead of evicting the oldest key, although
    a repeat is within at-least-once; one hour at 2.8 events per second reaches it, so
    test 50's "steady traffic never reaches the bound" is false at that rate. Evict and accept
    the repeat.
11. Outbox retry classification is undefined: no attempt limit (a poison row blocks the
    executor's whole outbox), unclear per-queue or global ordering, "not the registrant" is
    called permanent although it can be a race, and a row owed to a removed hub is kept
    forever.
12. Hub-sourced `executor.unreachable` and `executor.recovered` events carry each hub's own
    `eid`, so a reader of two hubs gets two lines for one condition.
13. Repository claims to correct: `RecorderQuestionPipe` does not use `ParkedQuestion` (that
    type belongs to the inert `PtyRunningAgent`; the recorder uses `PipeState::Parked`); the
    session socket already has `TaskManagerMessage::DeliverQuestionAnswer`, which routes to
    `deliver_answer`, so the answer request should extend it; `InboundRoutes` also carries
    `resize`.
14. Lock and writer assumptions: the PTY writer is a per-write `Mutex` and the recorder's
    `pty.rs` queues input asynchronously (`PTY_INPUT_QUEUE_LIMIT`), so "write returned, then
    the screen settles" can fire before the key reaches the PTY; DSR replies written through
    `set_write_reply` bypass any sequence lock. The incremental driver must wait for the writer
    queue to drain before starting the settle clock, and the spec must say how DSR replies are
    treated. `CLI/session.md` still says the daemon takes the input lock.
15. Tests that cannot pass or contradict the text: test 35 (without a cursor nothing is
    replayed, so a `done` child shows only in the `AH ended` count); test 7 ("no gap and no
    duplicate" against "resume may repeat"); test 50 (see 10); tests 26 and 55 (a previous
    master's position that verifies is unobservable, since reconcile replaces the interval).
    No test covers outbox overflow or the first events of an epoch.
16. `<g>` computed while a hub is unreachable at attach omits that hub's pairs, so the next
    resume reconciles spuriously. Safe, but unspecified.
17. Nits: "the protocol has no watermark" collides with the committed watermark; D10 counts the
    separator in the hub entry's 22 characters but not in the local entry's; the overflow
    `feed.gap` "names no session" although the hub-bound form must name queue and id range
    (readers never see them); test 57's "cursor of one hub entry" ignores the local entry of
    the default scope inside a session.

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
drivers; Rule 2 does not bypass the team gate. Also proposed: the launcher
exception and the incognito audience are evaluated on the reader chain (the session,
the sessions it continues, its alias predecessors; 32 links, cycle-safe), and a
session-bound reader is never in the audience as "the launching user"; the exception
needs no rules and holds offline; `queue`, `epoch` and `id` are replaced by the event's
random `eid` for a queue owner the reader cannot see (D18(d)); `--local` cannot learn a visibility change and reports the
generation of its cache; every output path calls the decision (the closed list in
§ Session visibility); and the upward step of the reader chain from a continuation to
the session it continues is taken only when the continuation's `resumed_by` is the
principal the original ran as, so resuming a manager is not a way to inherit its
fleet, and the same condition applies to the successor step of a rolling restart (a
successor record made by anyone but the principal the retired session ran as is ignored,
and a continuation resumed by someone else is registered with no launcher).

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
(d) the `data_sources` glob matches the whole source name and `*` crosses colons;
(e) observation is not gated by the consent boundary for agents, because it changes
nothing _(recommended; the alternative is an `allow_session_observe` flag)_; (f) a
repository that maps to no project is covered only by roles with no `projects` key;
(g) question labels are stored only in the restricted attention level and attached at
delivery after the Drive check; (h) agent-written text other than labels (`trust:
external` summaries and Manager Journal summaries) is gated the same way and an
observe-only reader gets the substrate's template _(recommended: it can hold the same
secrets as a label; the alternative is to show it to every observer)_.

**D3. Semantics of `ah session complete`, the ending lifecycle and its delays.**
Approved by the operator and no longer open: completion is the request category
`session.complete` for humans, bounded by the consent-boundary flag for agents whose
default is launcher-chain only. Still open author proposals: (a) `complete` is a
non-destructive mark on an `ended` session: attention ends, the session leaves the
standard views at once, the reaper is told the work is finished, nothing is
destroyed, `session.marked_complete` is emitted _(recommended)_; (b) **decided by the operator (2026-11-05):** also
usable on a running session, which then stops it with the semantics of `ah agent kill` and is marked once ended; (c) complete is a lifecycle feature specified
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
it lives). A continuation's own end restarts both timers for the continuation. (f) **decided by the operator (2026-11-05):** a mark can be undone with `ah session complete --undo`, refused once the reaper has cleaned up resources; still open: the
`--all` and `--include-cleared` spellings, the flag spelling `allow_session_complete`
and its CLI form, and whether `resume` of a cleaned-up session may rebuild from the
recording alone; and (e) `--launched-by X` also selects what continuations of X launched,
walking `continuesFrom` downward _(recommended: naming the manager's old id after
`resume --agent` still selects its fleet)_.

**D4. Outside-session scope, recovery by state and presence.** The command refuses
without `--launched-by` or `--session` (as drafted; confirmed by the operator,
2026-11-05, so a lone `--executor` or `--status` is not a fleet-wide scope). Reader slots, `--name` and `--takeover` were removed in answer to the
operator's question; `--since <cursor>` is kept (operator-confirmed). Settled by the
operator: stateless coexisting monitors, and the actionable set printed at every
attach. Open for confirmation: (b) presence means "at least one live monitor", with
per-instance heartbeat **and** delivery rows and the note skipping at the minimum over
live instances, a pending amendment of the channel spec, with stale rows removed after
`instance_gc` (10 minutes) and a new row starting at the queue head, not at 0; (c) `--snapshot` is kept
because it is that same output without streaming, the form for a scheduled wake that
cannot hold a process, and could be dropped in favour of `--until-event` alone; (d)
the `AH ended` count line on attach, and a no-cursor loss of endings older than the
window (the price of keeping no store of results); (e) the `AH ended` count covers
endings per class, abnormal ones and sessions marked complete included, so a `done` count
never drops because a manager marked workers complete; (f) a bare integer `--since` in the
default scope applies to the own-queue part only, and the fleet part starts from the
actionable set; (g) the snapshot line is always printed, even when nothing is
actionable, so a quiet fleet still yields a cursor; (h) `delivery_stall` of 5 minutes:
a monitor whose delivery position stands still that long stops pinning the note's
minimum even with a fresh heartbeat; (i) `--until-event`'s batch is events only and the
attach output is a preface, except that without `--since` a non-empty actionable set
is the batch (the alternative is to count the set as a batch always, which makes a
re-arm after a reconcile loop in a busy team).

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
only); the option-id form (`a<epoch>.<n>` from a per-epoch counter, persisted, and the same form for question ids); the `menu_settle`
of 100 ms (at most 2 s); exit 3 on a refusal and no retry (alternative: one retry
against the new record); a multi-select menu being `unrecognized` in the first slice
(alternative: a `multi` kind with set semantics); the `answer_grace` of 10 minutes and
the `answer_text_max` of 1000 characters; the free-text rules (no control characters,
bracketed paste where enabled, field verified before Enter); and that an agent caller
needs `allow_answer_blocking` as well as Drive, with `login_prompt` never answered by
an agent; the question-record state machine (`open`, `sending`, `closed`; `closed_by`
`us`, `other` or `unknown`; the in-flight mark written before the first key; a restart
during `sending` never resends and refuses as `interrupted`); `already_answered` only
for a record we closed with the same option and text digest; the epoch carried in question and option ids, in place of a counter handed over through the hub, which cannot be made safe; the failure transitions out of `sending` short of a restart; the landing check passing on the menu being absent without a settle (the last key closing
the menu is success, `closed_by: us`); the clear-field step before a retry of a partly
typed free-text field; the origin-held epoch (a new registrant takes `max(own, hub highest accepted + 1)`; the
current registrant's routine re-registration presents its current epoch and is accepted
without a bump; the hub rejects an epoch below its highest, a session changing executor only
through a hub registration, a daemon never starting an epoch on its own while the hub is
unreachable, only the current registrant or an authenticated executor migration being able to
register an existing session id, a superseded registrant being told and stopping, and its
old-epoch events being accepted without a time limit); and the dependency on an incremental driver, on a verified
answer request on the recorder's control link, and on carrying the question record in the
recorder's existing pipe (`RecorderQuestionPipe`), which `ah agent record` already runs in
production (D19(g)).

**D8. Workspace feed as a focus.** (a) Keep session attention a separate feed with
the workspace feed (commits, plans, issues) unchanged, and add it later as a
`workspace` focus of this command _(recommended)_. (b) Fold session attention into
the workspace feed's one ordered log.

**D9. Fold rules.** `burst_fold` 5, fold window 2 s, the cause definition, and the
never-fold list (`input`, anything with a `question`, `idle/no_report`). The operator's
goal is the fewest tokens; a lower threshold folds more. Proposed: `idle/done_reported`
**does** fold, because it is a finished-work report that follows the inbox answering
timeline whether or not the reader acts (the alternative is one never-folded warning per
finished worker, which for a 200-worker campaign is 200 lines before the automatic
answer). A line printed while events are held carries a cursor that does not pass the
oldest held event, so a crash inside a fold window repeats at worst and never skips.

**D10. Proposed numbers and vocabularies.** `source_timeout` 90 s (only where no
presence threshold exists, D16), `disk_low` 5 GiB, the 400-character line cap and its
truncation order, the 40-character label cap, the 10 000-key bounds (the multi-hub `eid`
set and the shown-set), the 100 ms settle, `instance_gc` 10 minutes, the attention
precedence order and the reason vocabularies are the author's proposals. So is the
cursor: positions of a hub feed are a keyed permutation of the hub's `seq` with a
**16-bit check value** on hub and local entries (the alternative is a plain `seq`, which
leaks the hub's event rate to every reader; an encrypted token does not fit the length
bound; the check value is an integrity check against a cursor damaged in transit, not a
security control, D18), the bound of the local feed plus three hubs and **103
characters** (the local entry is 22 characters with its tag and check, a hub entry is 22
characters or 23 when it holds a `before` token, the generation 9; 100 characters when no entry is a
`before` token), **one master key per feed with domain-separated HMAC labels**
(`fmon/pos`, `fmon/bef`, `fmon/chk`, `fmon/gen`, `fmon/tag`) for the position
permutation, the `before` permutation, the check value, the hashed counters and the scope
tags (one generation of rotation for the positions, `before` tokens and check values; a
rotation of the master costs every monitor one reconcile, and the purposes cannot be rotated
independently, D18), positions assigned in commit order and served up to a committed
watermark, the `before` string beside every hub event's position under its own label,
the `dedup_horizon` of 1 hour for the multi-hub `eid` set, and the visibility generation
as per-scope counters bumped only on a flipped decision or selection, appended as ordered
markers carrying a hashed counter and carried as a 32-bit hash. The exit-status numbers
(§ The command) are also author proposals, accepted by the operator as any sound choice.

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

**D14. Restart and reconciliation.** The cursor carries a **visibility generation**
that is the one the monitor has **applied**: a 32-bit hash that the reader's daemon
folds, under its own `cur` key, from the applied hashed counters `hc` of the principal's
scopes (per team, per user for personal sessions, per organization for rules; each `hc`
is minted by the feed under its `fmon/gen` label, so no raw counter leaves the feed),
together with the feed tags and the reader's session id (so a terminal's cursor and a
session-bound monitor's never match). A counter is bumped only when a change **flips**
what, or which sessions, at least one member of the scope has in view: a visibility
decision flipping, or a successor record or alias re-point moving existing sessions into
or out of a reader's expansion; gains as well as losses. Registrations and launcher or
continuation records never bump (a new registration needs none, since events after the
cursor are replayed under today's rules). Bumping on every launch was rejected: it makes
every re-arm in a busy team print a `reconcile`, and it leaks the rate of launches the
reader may not see. A flip reaches the reader as an ordered `visibility.flip` marker
sent to old and new members of the scope, its consequence lines (`[entered]`,
`session.hidden`) are differences against the monitor's shown-set, and the `<g>` of a
printed cursor is that of the markers whose consequence lines have all been printed, so
a monitor killed between the flip and its lines resumes with the old generation and
reconciles. The snapshot, its position and its generation are one atomic read. A restart
whose generation or feed set differs prints `reconcile`, the attach output, and continues
from its snapshot cursor, naming no session _(recommended: it confirms nothing to a
reader who lost access, and it delivers a session the reader gained)_; the alternative is
for the hub to remember what each reader was shown, which is state of its own. A
`feed.gap` printed for the same attach replaces the `reconcile`. A hub unreachable at a
`--since` attach is treated as a feed that joins later, with its cursor entry kept
unchanged until it returns. The counters are conservative per scope (a flip elsewhere in
a shared team costs one unnecessary snapshot) and keep state at O(teams + users); a hash
can miss one reconcile with probability 2^-32 (the alternative is a longer hash, which
the cursor bound limits). A hub joining a running monitor is a feed added to the
selection (snapshot lines, a cursor entry), and a fourth hub is named in `scope.narrowed`
and not read; a hub removed from the configuration leaves the selection with one
`scope.narrowed` line. `--status` is evaluated at event time on a stream and at call time
in a snapshot or `list`, as test 2 pins; after a reconcile the snapshot is call-time. The
`AH ended` count line on attach and the loss of older endings without a cursor are
D4(d).

**D15. Line grammar.** The grammar and shapes of § Line format are proposals the
golden test pins: `[snapshot]` in place of `c=` on attach-output entries and folds, the
`[entered]` marker for a session joining the selection mid-stream, the tagged local entry
and 8-hex generation of the cursor, the epoch-qualified question and option ids, the
`AH ended` classes (`done`, `killed`, `failed`, `crashed`, `lost`), `HH:MMZ` for times
on the line's own UTC date and the full timestamp otherwise, `-` for the missing
session or alias of executor and `session.hidden` lines, `read <entry path>` as the
`follow_up` of a journal entry, `source.recovered` as the recovery control line, the
truncation order of the 400-character cap, and the severity set of the channel
(`info`, `warning`, `error`).

**D16. Alignment with Fleet Observability** ([Fleet-Observability.md](Fleet-Observability.md),
whose decisions of 2026-11-04 are the operator's). (a) Names: this spec adopts _hub_ and
`--hub <NAME>`, and writes `ah session` as [CLI/session.md](CLI/session.md) does until the
rename to `ah sessions` lands (FOBS-AREQ6, FOBS-AREQ16) _(recommended)_; the alternative
is to write every command here as `ah sessions` now, ahead of the CLI spec. (b)
`executor.unreachable` and `executor.recovered` are derived from the hub's executor
presence state (entering and leaving `degraded`, FOBS-AREQ11 and Executor-Enrollment.md § 6.7.1) for an enrolled executor and from the "last
heard" and reverse stream of FOBS-AREQ10 for a direct daemon, with the threshold FOBS-AREQ11's missed-heartbeat count (3 missed heartbeats for `degraded`; a manager decision)
and `source_timeout` only the monitor's figure where no presence threshold exists
_(recommended: one notion of an executor being gone)_; the alternative is an
independent silent-channel detector, which can disagree with `GET /api/v1/executors`. (c)
Whether the event outbox shares machinery with the session-upload outbox of
Session-Routing's "owed" sessions, and shows its state under `event_relay` (not `relay`, FOBS's live-recorder state) in
`ah sessions show --json` _(open: this draft says only that events go to the hubs a
session is routed to)_. (d) Monitor events and FOBS key events (log lines) stay two
things with no shared names _(recommended)_.

**D17. What backs replay on the hub.** FMON-AREQ15 says the monitor keeps no store of
results. Replay across executors nevertheless needs the hub to hold the events its
executors relayed. No spec read for this draft says how long a hub keeps per-session
notification-queue events. (a) Assume the hub keeps a session's relayed events for as
long as it keeps the session's record and recording, with no expiry setting of its own
_(decided by the operator, 2026-11-05: it adds no knob and cannot outlive the history it copies)_; (b) give the
hub log its own lifetime, which is then a retention setting that FMON-AREQ15 argued
against; (c) keep no hub log and replay only from each origin, which makes `--since`
depend on every executor being reachable. The operator did not name the spec that owns
the hub's session-history lifetime, and this spec cannot; that remains a stated gap,
to be closed when that lifetime is specified.

**D18. Simplifications applied, and what each gives up.** Rounds 8 and 9 of the review
asked whether the cursor and dedup machinery could shrink; four parts were removed or
reduced because the spec's own architecture made them unnecessary. Each is an author
proposal.
(a) **The hub dedups at ingest** (`accepted_through` per `(queue, epoch)`, one integer per
queue, committed in the same transaction as the event and its attention level), and the
reader-side prefixes, `settled_through` watermarks, filtered watermarks and per-queue state
are gone. Architecture step 4 already gives each of the reader's own
sessions exactly one source (the hub's copy of its own origin is excluded) and serves the
own-queue part from the same local feed, so the overlap the reader-side machinery merged
does not exist; what remains is a plain bounded, expiring **set of `eid`s kept only while a
monitor reads two or more hub feeds**, for a session routed to more than one hub. _Gives
up:_ exact dedup beyond `dedup_horizon` or past 10 000 keys for a multi-hub reader (a rare
repeat, recognizable by session, kind and `ts` but not by `c=`), and the tolerance of an
out-of-order drain from one origin (the outbox drains each queue in order; an id above
`accepted_through + 1` is accepted with a gap marker, § Events, Dedup). _Recommended: apply._
(b) **The position check is 16 bits, not a 32-bit MAC**, on hub and local entries alike.
The security properties come from the principal-keyed permutation of hub positions and
from replay being evaluated under current visibility, so the 32-bit MAC bound nothing the
permutation did not; what the check still does is catch a cursor mangled in transit
(agents carry cursors as text), which a plain position cannot. _Gives up:_ 16 bits of the
"another principal's cursor is refused" guarantee (it holds with probability 1 − 2^-16) and
16 cursor characters per hub entry. _Recommended: apply;_ the alternative is no check at
all, which makes a damaged cursor resume silently at the wrong place, or the 32-bit MAC,
which costs 12 more characters per hub entry.
(c) **One master key per feed with domain-separated HMAC labels** replaces four
HKDF-derived subkeys: separation of purposes is the same (a value minted for one label is
never valid for another). _Gives up:_ independent rotation of the purposes (one rotation
changes the hashed counters and the scope tags together: one reconcile for every
monitor), which a single master could not deliver anyway. _Recommended: apply._
(d) **A random `eid` replaces the per-reader surrogate key.** The origin stamps every
event with a random 64-bit `eid` when it writes it. It is the dedup key on every path and
stands in for `queue`, `epoch` and `id` for a reader who may not see the queue's owner.
That removes the `fmon/sur` label, the per-principal MAC, and the need for a local
daemon key to mint surrogates. _Gives up:_ the property that two readers could not tell
they were shown the same event (an `eid` is the same for everyone), which matters only to
two readers who collude, and who could exchange the event itself; an `eid` names no
session and carries no count. _Recommended: apply._ Not simplified, and why: the
visibility generation, the flip markers, the shown-set and the fold-buffer rule each
serve a requirement that fails without them (the table in § Events, Why this much
machinery, and the section "Cursor and delivery machinery: what it buys").

**D19. Round-9 choices.** All author proposals. (a) **Re-registration:** a routine
re-registration by the current registrant presents its current epoch and is accepted
without a bump; the epoch moves only on a migration or when the registrant is behind
the hub (the floor), so a reconnect never invalidates open question and option ids; the
hub accepts old-epoch events from the registrant that held that epoch, without a time
limit. (b) **One outbox row carries the event and its attention level**, and the hub
commits the feed append, the attention upsert and `accepted_through` in one transaction;
the visibility counters are persisted in the transaction of their markers; an id above
`accepted_through + 1` is accepted with a gap marker; a row the hub rejects for good is
dropped by the daemon and does not block those behind it. (c) **`before` tokens** have
their own label (`fmon/bef`), so no `before` equals any `pos`, and a cursor entry that
holds one is marked with a trailing `_`; the longest cursor is **103 characters** (100
when no entry is a `before` token). (d) **The local entry has a 4-hex check value** under
the local master key; a daemon's **local feed serves one principal**, the user the daemon
runs as, so local positions stay plain; a shared executor runs one daemon per user, as
Auto-Daemonization already says. (e) **A position above the feed head is `feed.gap`**; a
hub restored from an older backup takes a new `feed_id` unless it replicated every
acknowledged event; executors resend the full attention level of each session on
re-registration. (f) **Retractions of attach-output entries** name their target as
`<session id>/<question id>` or `<session id>/<state>`. (g) **Answering lives in the
recorder** (§ Acting on events, Dependency): the recorder holds the screen model, the
fingerprint and the single PTY writer, and the daemon persists the records and counters
and relays over the recorder's control link. (h) **Executor migration** is a an
amendment of Session-Leadership-Migration.md (made 2026-11-05), not a mechanism that existed before it (§ Dependencies).
(i) **Multi-hub rules:** an outbox row is kept until every hub the session is routed to
has acknowledged it; a reader of two hubs merges a session's two levels by the greater
`(epoch, version)` and prefers the default hub on a tie; a session is `unknown` only when
every hub that carries it has been silent for `source_timeout`. (j) **A malformed
`--since`** (not a cursor, `start`, `now` or an integer) is exit 2; a well-formed cursor
that does not verify is `feed.gap` and exit 0. (k) **A superseded registrant's late
events** are informational and never make a session actionable. (l) **Executor events**
are written to an executor journal that is a queue like any other (epoch, id,
`accepted_through`), one per `(executor, source)` with source `daemon` or `hub`.

**D20. Option A, delivered in slices (decided by the operator, 2026-11-05).** The
cursor and delivery machinery stays as specified (Option A) and is built in the order
of § Cursor and delivery machinery: the local cursor, then the hub feed, then the
visibility generation together with the first multi-user hub release. The eight medium
items of § Known issues after review round 10 stay listed as work to resolve: each is
resolved, and its spec text corrected, before the slice that builds the part it concerns
is accepted. No further review rounds are scheduled for the draft as it stands.

## Tests to add

Integration tests with real processes, SQLite and PTYs. Each fake is justified in
the header comment of the test file that uses it: the **scripted agent TUI** prints the
screens the recognizers must classify, because real agents cannot be driven into a
usage limit or a proxy failure on demand (tests 4, 18, 29, 36); the **stub policy** swapped
in through the visibility seam (test 16) exists to prove the seam is the only decision
point, and every other visibility test runs the real organization configuration; the
**`tmux`/`screen` shim** that fails when executed (test 44) is the assertion itself; the
**presence fixtures** (test 54) stand for an enrolled and a direct executor, because the
real hub's presence thresholds are FOBS's and a test must control the clock. No other
object is faked.

1. **Membership:** a launcher chain of three sessions; `--launched-by` and the
   default scope select the transitive set; a re-pointed alias keeps its sessions;
   no agent-contributed property is read anywhere (the selectors work with none
   set).
2. **Selector parity:** one fixture fleet; the three selectors choose the same
   sessions in `ah session list` and in `ah agent notifications --snapshot`, and the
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
   its key; **hub ingest dedup:** an outbox resend after a lost acknowledgement is dropped
   at or below `accepted_through` and appears once in the feed, and a drained outbox event
   takes a later feed position and is delivered `late: true`, not dropped, including when
   events of other queues already reached the hub and the reader (no watermark exists to
   pass it); a daemon posting for a session it did not register is rejected; connections
   are only ever outbound to the hub. **Epoch handover:** a session moved to another
   executor with unsent events in the old outbox: those events are accepted once, with no
   time limit however late the old executor returns, and a late attention upsert from the
   old registrant never overwrites the new level (`(epoch, version)`). **Who may
   register:** another executor's registration of an existing session id is rejected as
   `session_exists` with no floor and no detail; the current registrant (daemon
   instance and device) re-registering with its current epoch is accepted unchanged, and
   one that is behind is given the floor once and succeeds on retry (test 72); an
   authenticated executor migration (the amendment of
   Session-Leadership-Migration.md, made 2026-11-05) supersedes the old registrant, which is
   told `superseded` (at its next connection if unreachable at the move), accepts no new
   events, drains its old-epoch outbox and never retries a registration. **One commit:**
   an outbox row carries an event and its attention level, and the hub appends the event,
   upserts the level and advances `accepted_through` in one transaction (test 73).
   **Cross-executor parent:** a child on one executor
   and its launcher on another: the event is written to the child's journal under
   one key and the launcher's reader gets it once; the same-executor child's
   `session.finished` reaches the manager once across the own-queue and fleet parts.
   **Commit order:** under concurrent writers a tailing reader is served only up to the
   committed watermark, so no cursor ever passes a lower position that has not yet
   committed (the property holds on a store that does not serialize writers).
   **Recipient:** `session.awaiting_input` goes to the launcher chain and to no second
   "campaign manager" with a relation of its own.
7. **Resume (property test):** kill a monitor at random points: restarted without a
   cursor it prints the actionable set and then live events, so nothing that still
   needs action is lost; restarted with `--since <cursor>` of the last line read it
   continues exactly, with no gap and no duplicate; repeats are recognizable by
   cursor. For `--until-event`: kill the agent after the event printed and before it
   was read, re-run without `--since`, and the actionable set (or the same event) is
   printed again; with `--since <cursor>` only newer events print. Nothing is stored
   under a name. **Crash inside a fold window:** four events of a foldable kind sit
   in the fold buffer when a reply-needing `input` line prints (with a cursor that does
   not pass the oldest held event); the monitor is killed before the fold flushes;
   resuming from that cursor delivers the four held events, and may repeat the `input`
   line, recognizable by its `c=`; no event is skipped. `--until-event` flushes held
   events before it exits.
8. **Gaps:** wiped hub database, a cursor pointing before the retained history, a
   cursor from another feed: each yields `feed.gap` then a snapshot; no replay is
   promised beyond the retained stores.
9. **Snapshot equals level** after random event sequences, against `ah session list
--json`.
10. **Executor faults:** SIGKILL a daemon → `executor.unreachable` within
    the executor kind's presence threshold (a controllable fixture clock, as test 54),
    sessions `unknown`; restart → `executor.recovered`, drained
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
14. **Line format:** golden lines for all shapes of the shapes table (event with and
    without attention, executor, journal, `session.hidden`, attach-output entry,
    attach-output fold, mid-stream `[entered]` entry, fold, `AH ended`, the `snapshot` line busy and quiet, `reconcile`, a provider
    menu with `resumes_at`, `idle` with `inbox`, `degraded` with `count` and
    `session.continued`), parsed by a parser written from the ABNF alone and
    round-tripped: every `AH`, `AH~`, `AH=` and `AH fold` line carries `c=` (the attach-output entries and
    folds carry `[snapshot]` instead, and `AH ended` and the control lines other than
    `snapshot` carry none); every example line of § Line format parses, and `q=` and `opt=` where a question is open; `AH~` and `AH=` carry `of=`
    naming the line they retract or replace, by its cursor, or by `<session id>/<question id>`
    or `<session id>/<state>` when that line was an attach-output entry with no cursor
    (test 71); times on the line's UTC date are
    `HH:MMZ` and others full timestamps; an option list over the 400-character cap
    loses its summary first, then label length, then labels, and never an id or the
    `follow_up`; the `opt=-` form; the label `a1.9:Wipe everything` is quoted so the
    parser sees one option; an alias with newlines, ANSI escapes or an instruction-like sentence
    prints `?`; an `[external]` summary is marked; a 10 KB summary keeps ids and
    `follow_up`; a cursor that does not match the `cursor` rule (a missing tag, a check value that is not 4 hex characters on a local or a hub entry, a `before` marker anywhere but the end of a hub entry, upper-case hex, a generation that is not 8 hex characters, a character outside `[A-Za-z0-9._:~-]`), or a question or option id that does not match `qid` or `oid`, drops the line; the
    snapshot collapses to one line carrying the continue-from cursor; a repeat after
    a crash prints the same `c=`; a summary with non-ASCII text (including the `…`
    truncation mark) parses, while a summary containing a C0 or C1 control character is
    escaped first; an alias or executor that fails its grammar prints `?` and parses; an
    attach-output fold of sessions that joined the selection carries `[snapshot]` and
    `[entered]`; the JSON form of every control line (`reconcile`, `feed.gap`,
    `scope.narrowed`, `source.degraded`, `source.recovered`, `feed.snapshot` begin and end,
    `attention.snapshot`; the internal `visibility.flip` is never printed and is not part of this
    round trip, test 62 covers it) round-trips as a control object; a script (`abnf_test.pl` style, run in CI) extracts
    the fenced example lines of § Line format and fails the build if any does not parse. An `AH~` or `AH=` line without `of=` does not parse (the grammar, not a comment, requires it), a session id ending in a colon is dropped, and `source.degraded` and `source.recovered` carry `hub=<name>`; `scope.narrowed` carries it when it names a hub (a removed hub, a hub not read) and not in the sandbox form or the more-than-three-hubs form, which name the missing route or the hubs in the detail.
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
    **Queue, id and watermark leaks:** a reader who sees worker W but not its launcher
    M gets W's `session.finished` with its `eid` and no `queue`, `epoch` or `id`, so M's
    session id and event count are not exposed; the `eid` is random, the same for every
    reader and every path, and names no session; the protocol has no watermark, so M's
    queue is named nowhere on the way to that reader, and
    a two-hub reader's `eid` set drops a repeat of the event by its `eid`; `AH ended` and `cleared=` count only visible sessions; the cursor's
    generation moves for team members without naming a session; `session.hidden` is
    synthesized per reader and appears in no queue, journal or feed log.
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
    snapshot, emits `session.marked_complete` (`mark=set`), tells the reaper the work is
    finished and requires the `session.complete` grant. On a running session it stops the
    session first with the semantics of `ah agent kill` and marks it once it has ended; a
    refused or failed stop marks nothing (exits 3 and 1). `ah session complete --undo`
    restores the ending's attention and, within `view_clear_after`, the standard views,
    emits `mark=cleared`, and is refused with `not_marked` for an unmarked session and
    with `cleaned_up` (exit 3, nothing changed) once the reaper has reclaimed resources.
    **Quiet fleet:** two hundred workers finishing with `outcome: done`
    leave an empty default snapshot and `--until-event` blocked; a crashed worker
    stays until marked complete.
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
    needs an `ended` session and no verb clears the mark (an in-place `ah session resume`
    of a dormant session emits `session.resumed` with a fresh key and has no mark to
    clear); resuming a cleared-out `done` session whose
    resources were already cleaned up is a continuation (`resume --agent`): a new id,
    `session.continued`, delivered to a monitor that had settled the ending, and the
    continuation joins snapshots under the visibility rules (including the launcher
    exception) while the original stays ended and marked complete.
20. **Refusals:** no selector outside a session lists the options; `--database` with
    a fleet scope other than the lone own-session form; a bare integer `--since`
    with a selector.
21. **Coexistence:** the bootstrapped monitor and a hand-started `ah agent notifications`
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
    was down: the restart with `--since <cursor>` prints `AH-CTL reconcile`, the
    attach output and continues from the snapshot's cursor, and names no session;
    **a session the reader gained while the monitor was down** (a grant added, a team
    joined, a session made visible, with no new event for it) is likewise a changed
    visibility generation: the restart reconciles, the session appears in the
    snapshot, and it is not replayed from before the grant; a hub added to or
    dropped from the feed set reconciles too; replay never delivers an event the
    reader may not see under today's rules; a running monitor still emits one
    reason-free `session.hidden` for a session it showed; a cursor of another
    principal is refused with `feed.gap` (the check value differs; with probability
    1 − 2^-16, asserted on fixed fixture keys); two hub positions of one principal taken
    at different times reveal no event rate (the permutation); a damaged position or
    check value is refused (4 096 sampled cursors, each with one randomly chosen digit
    altered, so 4 096 trials at a miss probability of 2^-16 each, about 0.06 expected
    misses: the assertion is at most one miss; a fixed seed fixes the sample); a rotated key is accepted for one
    generation and refused after; the longest cursor (local feed, three hubs, all three
    entries `before` tokens, an 8-hex generation) is 103 characters and a cursor with no
    `before` token is 100; two feeds whose tags collide are matched
    in the stable feed order and told apart by the check value, and with more than three hubs the default view reads the local feed and the first three
    and says so with `scope.narrowed` (it neither fails nor guesses), also when a fourth
    appears while running; a generation that
    moves for a change not affecting the reader costs one reconcile and no loss.
    26a. **Generation counters:** a rule or role change that flips some member's
    decision bumps the organization counter, a session growing a resource a team member
    is not granted (or turning incognito) bumps that team's, and a personal session's
    flip bumps the user's; a change that flips nobody's decision, a **registration**, a
    launcher or a continuation being recorded, and a teammate launching an incognito
    session bump nothing, so no reader's `<g>` moves and no re-arm reconciles; no
    per-principal marker is written (the hub's state grows with teams and users, not
    with principals times events). `<g>` is a hash: a principal that leaves team T
    (counter 5) and joins team U (counter 5) gets a different `<g>`, which a sum of
    counters would not give; two values of one principal reveal no count or distance;
    the value moves when either of two hubs' counters moves. A `visibility.flip` marker
    carries a scope tag and a hashed counter, and no raw counter appears on the wire or in
    the daemon.
    26b. **Local feed identity:** a cursor taken on executor A and used on executor B,
    and a cursor taken before the daemon database was wiped and recreated, carry another
    local tag and yield `feed.gap` and a snapshot, instead of being read as positions of
    this feed (in particular when the foreign position lies beyond the new index, which
    would otherwise wait for events that never come); the local position is 12 hex
    characters followed by a 4-hex check value under the local master key (test 70). A
    daemon that lost its database also lost its `cur` key: the attach
    prints `feed.gap` and the attach output and **no** `reconcile` (the gap already
    rebuilds the model); `reconcile` appears only when `<g>` differs and no gap was printed.
    26c. **A flip not yet applied (finding of the review of 2026-11-05):** reader R is
    granted a session X that is already in `input`; the hub appends the
    `visibility.flip` marker; the monitor is killed **after** the marker reached it and
    **before** the `[entered]` line for X was printed (also with the line sitting in the
    fold buffer among a burst of entered sessions). Resuming from the last cursor it
    printed, which carries the old `<g>`, prints `reconcile` and the attach output, and
    X's pending question appears in it; the same for a loss, with the `session.hidden`
    line never printed: the resumed monitor reconciles and the session is gone from its
    snapshot. A cursor printed **after** the consequence lines carries the new `<g>` and
    resumes without a reconcile. No cursor ever carries a generation whose consequence
    lines were not delivered.
    26d. **Selection flips:** a successor record (rolling restart) or an alias re-point
    moves M's workers, two of them in `input`, into the reader chain of M′ or the
    expansion of `--launched-by @fleet-manager`; a stateless re-arm `--until-event
--since <cursor from before the change>` prints `reconcile` and the attach output
    with the two sessions instead of missing their edges; a successor record by a
    principal other than the one M ran as changes nothing (no bump, no chain step).
    26e. **Cursor bound to the reader:** a cursor printed by a person at a terminal and
    used by a session-bound monitor of the same principal (and the reverse) reconciles,
    and so does a cursor from another reader chain; the same reader resuming its own
    cursor does not.

27. **Endings:** a monitor restarted without a cursor prints the actionable set and
    one `AH ended` count line (per ending class, abnormal endings and sessions marked complete
    included, with ids when at most five), and `complete` of workers does
    not lower a `done` count; with a cursor the count since it plus `cleared=`, and
    after a `reconcile` the since-cursor form; `--snapshot` prints the same output,
    `AH ended` included, and a quiet fleet still prints the snapshot line with a
    cursor; a crashed worker cleared by the view-clearing
    delay produces an `AH~` retraction on attached monitors, run by the hub for the
    hub feed and by the local daemon for the local feed; `complete` of a session whose
    ending is only `lost` is refused with exit 3 and accepted once confirmed, and
    early cleanup never applies to `lost`.
28. **Re-arm loop:** with a crashed worker still actionable, `--until-event` without
    `--since` exits at once on every run with the actionable set (documented), with
    `--since <cursor>` it blocks until a newer event; the first run's `snapshot` line
    carries a usable cursor; a quiet fleet and an ended-only fleet print the preface
    (`AH ended`, the `snapshot` line) and keep blocking, a lone `snapshot` or
    `AH ended` line never ends the run; a worker ending `done` while the agent was away
    is reported once as an event **under the default focus** (the `attention` group
    carries non-actionable endings, so "all workers done" is deliverable without
    `--focus info`), and in the `AH ended` count of the next attach.
    **Busy team:** teammates launch and finish sessions continuously (registrations
    bump nothing); a re-arm with a cursor blocks for the next event and does not print
    `reconcile` on every run; when a real flip happened, the run prints `reconcile` and
    the preface, then keeps blocking for the next event after the snapshot's cursor and
    exits with that event, not with the preface.
29. **Question safety:** `--text` with a newline, ESC or another control character, or
    longer than `answer_text_max`, exits 2 and sends nothing; free text reaches a
    bracketed-paste TUI as a paste and the field is verified before Enter; a label
    containing `a1.9:Wipe everything` is sanitized and quoted and `a1.9` is not an option
    id; a question that closes and reappears with identical text gets a new question
    id and the slow monitor's old option id is refused as `stale_question`; a question
    whose subject (the command or file) differs but whose text is the same is a new
    instance; a multi-select menu is `unrecognized`; the option counter survives a
    daemon restart (no id is reissued); two callers answering one question send keys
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
    marked complete; an in-place resume of a dormant session emits `session.resumed` (no
    verb clears a complete mark, and the original stays marked after a continuation); the view-clearing and cleanup delays restart from the new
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

33. **Continued manager:** manager M launched W1 and W2 and ended; `ah session resume
--agent`, run by the user M ran as, brings it back as M′ (a new id). The monitor inside M′ (default scope and
    `--launched-by`) shows W1 and W2 and their events with no grant on their
    resources (the launcher exception follows the reader chain); an incognito W stays
    visible to M′ through the chain; a fabricated `continuesFrom` cycle ends the walk
    at the session already visited, and a chain of 33 links is walked to 32.
34. **Incognito and session-bound readers:** an incognito session S launched by user
    U through manager A: U at a terminal sees it; a worker running as U under manager
    B does not (the launching user is not in a session-bound reader's audience); A and
    A's chain do; a driver who does not satisfy Rule 1 does not.
35. **Own queue, fleet part and cursors:** in the default scope a same-executor
    child's `session.finished` is delivered once, from the local feed, with one key
    and one `c=`; after a kill and restart without a cursor the repeat is recognizable
    by that `c=`. A bare integer `--since 41` resumes the own-queue part only, prints
    the actionable set and a snapshot line for the fleet part, and is not refused
    because of the implicit `--launched-by`; with an explicit selector or two
    `--session` it exits 2. A quiet fleet: `--snapshot` prints `snapshot actionable=0`
    with a cursor, and `--until-event --since <that cursor>` returns the event raised
    in between (a worker went `input` and was answered), so no window is lost.
36. **Question state machine:** a person answers through `attach`: the record closes
    `closed_by: other`, and the agent's `--answer` is `stale_question` or
    `no_question`, never `already_answered`, and does not learn the person's choice.
    The agent's own answer, retried with the same option (and the same text digest for
    free text), is `already_answered`; with a different option or text it is refused
    naming the recorded answer. The daemon is killed after the `sending` mark is
    written and before the first key: on restart a retry never resends (the question
    still open is `interrupted` with the current record; the question gone closes as
    `closed_by: unknown` and the retry is refused). A restart with the hub unreachable continues the epoch and the persisted counter
    (no id is reissued); a session moved to another
    executor starts a new epoch and its ids carry it (`a2.1`), so none equals an id the
    old epoch issued even when the hub never learned the old counter (the old executor
    is killed right after printing `a1.3`), and an old epoch's `a1.3` is
    `stale_question`. The per-epoch counter survives a daemon restart.
    **Failures short of a restart:** a key mismatch after two of four keys with the same
    question still open returns the record to `open` with `keys_sent` of two in the
    reply, and a retry navigates from the live highlight; the menu gone after the
    mismatch, before the last key, closes it `closed_by: unknown` (or `other` when a
    person's input was seen) and replies `no_question`; **the menu gone after the last key**
    (an approval whose output streams at once, so the screen never settles) is success:
    exit 0, `closed_by: us`, no settle required, and a retry of the same option is
    `already_answered`; a different question on screen closes the old record and
    opens a new one with new ids; a screen that never settles replies `unsettled`; the
    record is never left `sending` after a reply, and every case exits 3.
37. **Labels at delivery:** inspect every store: no label and no question text in the
    own-queue copy, the attention journal, an outbox row or a feed-log entry (only
    ids, kind and option ids); the restricted attention level holds the labels and
    they are attached after the Drive check, so the launcher's own-queue copy read
    without Drive shows none, an observe-only reader gets `kind` and `opts`, a Drive
    reader gets the labels, and a replayed event after its instance closed shows ids
    without labels. **Agent-written text:** a `trust: external` summary and a Manager
    Journal entry's summary appear in no queue, journal, outbox or feed-log copy (only
    the template does); a Drive reader's line carries the text and `[external]`, an
    observe-only reader's line carries the template or `(text withheld)` and no
    `[external]`; a reader who sees the session only through the launcher exception and
    holds no Drive gets the template too.
38. **Observation is not boundary-gated:** an agent caller with
    `allow_answer_blocking = none` and `allow_session_complete = none` still observes
    every session its principal's grants and chain admit, and is still refused
    `--answer` and `complete` where the flags say so.
39. **Unmapped repository:** a session touching a repository that maps to no project
    is hidden from roles with a `projects` list, visible to a role with no `projects`
    key, and visible to its launcher chain.
40. **Offline and local:** a daemon that has never connected, or whose hub is
    unreachable, still shows a manager the workers it launched (launcher exception)
    and shows the local user only their own other sessions; `--local` reports the
    generation of its cache, a revocation is learned only at the next sync, and a
    cursor taken before it reconciles afterwards.
41. **Stalled instance:** a monitor instance with a fresh heartbeat whose delivery
    position has not advanced for `delivery_stall` while events were pending is ignored
    for the note's minimum (the note then delivers); a healthy second instance still
    sets the minimum.
42. **Finished-work flood:** two hundred workers reporting `idle/done_reported` inside
    one window produce one fold line with the ids (up to the cap, then `+K`); an
    `idle/no_report` worker keeps its own line; both follow the inbox timeline.
43. **Hub joining mid-run:** a second hub connects while a monitor runs: its
    actionable sessions arrive as `[snapshot]`/`attention.snapshot` lines, the cursor
    gains an entry; a fourth hub yields `scope.narrowed` and is not read. **More than three hubs at
    attach:** a user connected to five hubs gets the local feed and the first three (the
    default hub first, then by name), one `scope.narrowed` line naming the other two, a
    cursor of at most 103 characters, and exit status 0 (no failed attach); `--hub <NAME>`
    reads exactly that hub, including a hub outside the first three.
44. **No multiplexer (FMON-AREQ7):** the detectors and the monitor run with `tmux` and
    `screen` replaced on `PATH` by a shim that fails the test when executed; nothing
    invokes it, and the recognizers read the recorded PTY stream.
45. **One vocabulary (FMON-AREQ9):** the help text and output of `ah agent notifications` and
    the help text of the selector flags on `ah session list` and `ah inbox list|watch`
    use _executor_ and _hub_, take `--hub <NAME>` (the spelling of FOBS-AREQ16: until it
    lands the test asserts instead that the three commands spell the option alike, as
    `--server`, and `CLI/inbox.md` states the pending rename) and contain no _host_
    outside quoted physical-machine prose; the `host` field that `ah inbox list`
    already prints ([CLI/inbox.md](CLI/inbox.md): the machine's hostname, such as
    `nixos-ci-bare-002`) is existing output, not a term of this spec, and is not asserted
    absent; the selector flags parse and select identically in the three commands;
    `--json` and `--format json` give the same output; the extended `--since` and
    `--executor` are documented in each spec that has the flag; every `follow_up` is built
    from the one command-name constant, so changing it (`ah session` to `ah sessions`)
    changes the golden lines and no line hard-codes the group name; `CLI/inbox.md` states
    the pending `--hub` rename.
46. **Combined and focused streams (FMON-AREQ13):** a combined monitor and three
    differently-focused monitors run on one scope; the union of the focused streams
    equals the combined stream, each carrying the control lines; `--focus` applies to
    the own-queue part and the fleet part alike.
47. **No retention of its own (FMON-AREQ15):** the only monitoring state besides the
    in-memory shown-set and `eid` set is the hub's: the visibility-generation counters, the
    `visibility.flip` markers, `accepted_through` per queue, the attention per session and
    the outbox on each executor (all bounded as § Events states), and the index over
    retained events; deleting a session's retained history removes its events from
    replay (gap and snapshot), including the hub's copy (D17); the monitor writes nothing
    under a name and has no retention key in its configuration.

48. **Continuation chain needs the same principal:** manager M (run as user U) launched
    W1; user V, who may drive M but is not U, resumes it with `--agent`: the
    continuation M′ does not inherit the exception over W1 (the upward step is refused
    because `resumed_by` is not the principal M ran as), so M′ sees W1 only if V's own
    grants admit it under Rule 1, while the same resume by U keeps W1 visible; the
    default scope and `--launched-by` behave alike; a cycle ends the walk. **Successor
    step:** a successor record made by the principal the retired manager ran as extends
    the chain, one made by anyone else is stored and ignored; **downward:** when V resumes
    worker W with `--agent`, the continuation W' is registered with no launcher, is not
    "mine" of U's manager and appears only where Rules 1 and 2 admit it; the same resume
    by U copies the launcher and stays in U's fleet.
49. **`--launched-by` follows continuations downward:** after M is continued as M′ and
    M′ launches W3, `--launched-by M` selects W1, W2 and W3, `--launched-by M′` selects
    W3 and (through the chain) W1 and W2; the walk stops at 32 links.
50. **Multi-hub `eid` set expires:** a monitor that reads two hubs and runs longer than
    `dedup_horizon` with steady traffic never reaches the 10 000-key bound (keys older
    than the horizon and the keys of cleared or hidden sessions are evicted, so no
    spurious `feed.gap` and snapshot); a duplicate of an event that arrives through the
    second hub within the horizon is dropped; one arriving after the horizon may print
    again and has the same session, kind and `ts` as the first print; a monitor that
    reads one hub plus the local feed holds no `eid` set at all (nothing is allocated for
    it).
51. **`session.hidden` under every focus, `AH ended` scope:** with `--focus journal` a
    session that stops being visible still yields its reason-free `session.hidden`
    line; the `AH ended` count covers only the endings of the sessions in the reader's
    selection, not a teammate's.
52. **`unknown/deregistered`:** a clean executor shutdown leaves the session
    `unknown/deregistered`, which is not actionable and raises no alarm, while a dead
    daemon yields `unknown/source_unreachable`, actionable, with `executor.unreachable`;
    one `source.degraded` subsumes the `unknown` transitions of a hub outage into a
    single line with a count.
53. **Event ids that name a hidden queue (`eid`):** an event written to a launcher's
    queue, for a worker the reader sees but whose launcher it does not (a rule change
    made the launcher invisible while the worker stays visible), reaches the reader with
    its `eid` and without `queue`, `epoch` or `id`, on the hub feed and on a daemon that
    has cached rules from a hub; the `eid` is the same for every reader and for every
    path, is random (no key is involved, so a daemon that never connected mints it too),
    names no session and carries no count; a daemon that has never connected shows its
    user their own sessions with `queue`, `epoch` and `id`, as the user may see all of
    them, and has no redaction case.
54. **Fleet Observability alignment (D16):** an executor whose hub presence state goes
    `degraded` yields `executor.unreachable` for its sessions and `executor.recovered`
    when it leaves `degraded`; a clean deregistration yields neither; the
    monitor's `executor.*` events and `GET /api/v1/executors` agree on the executor's
    state at every step of the sequence. **Direct daemon:** a direct (non-enrolled)
    daemon whose reverse stream drops and whose last heard passes the threshold yields
    `executor.unreachable`, and `executor.recovered` when the stream returns (FOBS-AREQ10,
    which has no `offline` state for it); the `event_relay` key, not `relay`, carries the
    event outbox state in `ah sessions show --json`.

55. **Key labels:** a value minted under one label is not accepted under another (the
    labels are `fmon/pos`, `fmon/bef`, `fmon/chk`, `fmon/gen`, `fmon/tag`, and the reader
    daemon's `fmon/cur`): a position is not a `before` token, a check value is not a
    hashed counter, a scope tag is not a hashed counter (domain separation by label under
    the one master key: swapping the label in the verifier makes each fail); after a
    master-key rotation the previous generation's positions, `before` tokens and check
    values still verify once and then yield `feed.gap` and a snapshot; the same rotation
    changes the hashed counters and the scope tags, so every monitor reconciles exactly
    once with `AH-CTL reconcile` and no loss and no event repeats (an `eid` does not
    depend on any key); rotating the reader daemon's `cur` key reconciles every monitor
    once; a daemon whose `cur` key was lost prints `feed.gap` and the attach output and no
    `reconcile`.

56. **Hub receives every event (FMON-AREQ11):** with a recording hub, every event and
    attention upsert a daemon admits, including `info` kinds and `trust: external`
    summaries, reaches the hub (nothing is withheld by the executor), and the hub's
    visibility decision, not the executor, narrows what a reader gets.
57. **`--hub <NAME>`:** `ah agent notifications --hub b` reads only hub b's feed with a
    cursor of one hub entry; an unknown name exits 1 naming the choices; the same
    option parses identically in `ah session list` and `ah inbox list|watch` (gated on
    FOBS-AREQ16 like test 45: before it lands the test runs with `--server`).
58. **Epoch authority:** a registrant restarted with the hub unreachable **continues its
    epoch** and its persisted counters and issues ids in that namespace (no `own epoch + 1`
    is taken offline); a routine re-registration by the current registrant presents its
    current epoch and is accepted without a bump (test 72); a registration whose epoch is
    below the hub's highest is rejected with the floor and succeeds on retry by the
    current registrant only; a session changes executor only through an authenticated
    executor migration, which is a hub registration; the hub never gives a new
    registrant a number an offline restart could already have used; no sequence of
    crashes, offline restarts and moves reissues an event key or a question or option id
    an agent holds (a state-machine test over those operations asserts every issued id is
    unique over the session's lifetime). Another executor's registration of the id is
    `session_exists` (test 6). A daemon whose database was recreated holds none of the
    old sessions and relays nothing for them until the hub gives it a floor.
59. **Dedup sizing:** two hundred workers finishing together with twenty events each,
    read through two hubs, stay under the 10 000-key bound (no `feed.gap`); a synthetic
    load of more than 10 000 distinct keys inside the horizon on a two-hub reader yields
    one announced `feed.gap` and a snapshot and loses no actionable state; the same load on
    a one-hub reader produces no gap, because it keeps no `eid` set.
60. **Free-text retry:** a `--text` answer that stops with the field half typed and
    is retried clears the field first and ends with the text exactly once; an adapter that
    cannot clear its field refuses the retry as `not_landed` with `keys_sent`.
61. **Executor event sequence:** a reader who sees one session on an executor cannot
    infer the executor's event count: no executor event line or JSON carries a plain
    counter (the `eid` is random, the executor journal's `id` is shown to no reader); over 1 000 pairs of
    positions of consecutive events taken at different times, the fraction that increase
    is between 40% and 60% (a fixed fixture seed fixes the exact number) and no pair differs by exactly one position (the permutation
    leaves no monotone or adjacent trace).

62. **Markers reach old and new members; the shown-set makes them idempotent:** a
    reader removed from a team while its monitor runs receives the `visibility.flip`
    marker and prints `session.hidden` for each session of that team it had been shown
    and none for a session it was never shown; a reader added to the team gets
    `[entered]` lines for the team's actionable sessions; the same marker delivered twice
    (a reconnect, or two monitors on one daemon) prints nothing the second time; the
    shown-set is bounded at `shown_max`, past which the monitor reconciles.
63. **Atomic snapshot:** with a writer committing flips continuously (a controllable
    interleaving fixture) while a monitor attaches, the snapshot's sessions, its position
    and its generation always agree: no session appears both in the snapshot and as an
    `[entered]` line after its cursor, none is missing from both, and a flip committed
    after the read is a marker after the cursor.
64. **Held events are purged when a session is hidden:** four foldable events of
    session X sit in the fold buffer when a flip hides X; the monitor prints
    `session.hidden` for X, the later flush neither names X nor counts it in `n=` or
    `+K`, and the next cursor's held bound is recomputed over what remains.
65. **A hub unreachable at attach, or removed:** a `--since` attach with one of two
    hubs unreachable prints `source.degraded hub=<name>` once, attaches the other feed
    (with a `reconcile` over it when its generation differs), carries the unreachable
    hub's entry unchanged in every cursor it prints, and on the hub's return verifies it:
    a good entry resumes with `[entered]` lines, a bad one is a `feed.gap` for that feed
    alone; removing a hub from the configuration while the monitor runs prints one
    `scope.narrowed hub=<name>` and drops its entry from later cursors.
66. **Presence rows:** an `--until-event` re-arm loop leaves no stale rows (each exit
    withdraws its two rows); the rows of a killed instance are removed after
    `instance_gc`; a new instance without a cursor starts its `monitor-delivered` row at
    the queue head, so it does not pin the note's minimum at 0 and the note does not
    redeliver the queue, while `--since start` starts it at 0.
67. **Secondary daemon:** a session on a secondary daemon (custom ACP socket) is visible
    through `--local` on its own executor and is not relayed through the hub's daemon
    channel; `prompt --answer` for it through the hub is refused with a message that names
    the limitation.

68. **`before` tokens do not chain events:** over a fixture of 1 000 consecutive hub
    events, no event's `before` equals the `pos` of any event of the stream (they are
    minted under different labels, `fmon/bef` and `fmon/pos`), so a reader cannot tell
    that two events are adjacent; a cursor entry that holds a `before` token (marked
    with a trailing `_`) resumes exactly at the held event; each kind verifies only under
    its own label, so swapping the labels in the verifier makes each fail.
69. **Cursor above the head, hub restore:** a cursor whose hub position is above the
    feed's committed head yields `feed.gap` and the attach output, not a wait for events
    that never come; a hub restored from an older backup takes a new `feed_id` unless it
    replicated every acknowledged event, so every pre-restore cursor yields `feed.gap`;
    after the restore the executors resend the full attention level of each session on
    re-registration, so the snapshot is correct although the outbox rows acknowledged
    before the restore are gone (an `input` whose event was lost with the backup is still
    in the snapshot).
70. **Local cursor damage:** every sampled single-digit corruption of a local entry is
    refused (its check value), with the same bound as test 26; a local entry from another
    daemon or a recreated database yields `feed.gap`.
71. **Retraction of a snapshot entry:** a menu seen only as an attach-output entry
    (`[snapshot]`, no cursor) and then answered yields an `AH~` line whose `of=` is
    `<session id>/<question id>`; an abnormal ending seen only in the attach output and
    then cleared by the view-clearing delay yields an `AH~` with `of=<session id>/ended`;
    both parse by the grammar and name no session the reader may not see.
72. **Same-registrant re-registration:** ten reconnects of the current registrant in a
    row (hub blips, a terminal-status re-register) leave the session's epoch, its event
    keys and its question and option ids unchanged, so an open `a1.2` is still valid after
    them; the registrant's old-epoch outbox rows are accepted after a reconnect; a
    registrant that is behind the hub (a restored database) is given the floor once and
    then registers; a different executor's registration is `session_exists`; the epoch
    moves only on a migration or a floor retry.
73. **Event and attention level are one commit:** with the hub killed at random points
    inside the transaction that appends an event, upserts its attention and advances
    `accepted_through`, the three always agree after the restart: no state shows a cursor
    past an `input` event with the level still `ok`, no event is in the feed without its
    level, and a resend of the same outbox row is dropped and acknowledged once.
74. **Hub durability and gaps:** the visibility counters and every `accepted_through`
    survive a hub restart, so a hashed counter never repeats an earlier value; the first
    event of a queue at a hub sets its base; an event with an id above `accepted_through +
1` and no gap marker is accepted and the hub appends a gap marker for that queue; a
    row the hub rejects permanently (`session_exists`, `superseded`, not the registrant)
    is dropped by the daemon, counted in the `event_relay` state, and never blocks the
    rows behind it, while a transient error is retried in order.
75. **Recorder is the control point:** `prompt --answer` for a session recorded by
    `ah agent record` is relayed by the daemon to the recorder over its control link; the
    recorder holds the vt100 model, the question's fingerprint and the PTY writer; a
    person's `attach` input reaches the PTY only through the same recorder lock, so it
    waits behind a sequence; the control link is cut between two keys: the recorder stops
    sending and, on reconnect, the record is refused as `interrupted` with the live
    question; no key bypasses the recorder's verification.
76. **Two hubs, one session:** a session routed to two hubs keeps its outbox row until
    both hubs acknowledged it (a down hub holds it, bounded by that hub's own overflow
    rule and its own gap); a reader of both hubs merges the two attention levels of the
    session by the greater `(epoch, version)` and prefers the default hub on a tie; the
    session is `unknown` only when every hub that carries it has been silent for
    `source_timeout`; an event through both hubs is dropped once by its `eid`.
77. **Zombie and migration:** a superseded registrant's late old-epoch events are
    delivered `late` and never make a session actionable (its attention upserts lose by
    `(epoch, version)`); the registrant is the pair device and daemon instance, so a
    second daemon on one device is another registrant and a restart of the same daemon
    (instance persisted with its database) is the same one.
78. **Malformed cursor:** `--since c1.zz` (does not match the cursor grammar, upper-case
    hex included) exits 2 with "not a cursor"; a cursor that parses but does not verify
    (a damaged digit, another principal's) is `feed.gap` and the attach output, exit 0.
79. **Executor events:** an `executor.problem` resent by the daemon is dropped at the hub
    (the executor journal is a queue with its own epoch, id and `accepted_through`); the
    hub's own `executor.unreachable` is never resent; the two sources do not share a
    namespace; the executor events carry an `eid` and no plain counter.
80. **`AH ended` with only `cleared`:** a `--since` attach after which the only change is
    that the view-clearing delay cleared three abnormal endings prints `AH ended <ts>
cleared=3 -> ...` and parses.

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
- [Fleet-Observability.md](Fleet-Observability.md) — the renames (`ah sessions`, hub, `--hub`), executor presence and the log-side key events; see D16.
- [Session-Routing.md](Session-Routing.md) — the hubs a session is routed to, and so the feeds its events reach.
