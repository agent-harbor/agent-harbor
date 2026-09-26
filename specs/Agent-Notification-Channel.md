<!--
SPDX-FileCopyrightText: 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Agent Notification Channel (`ah agent monitor`)

[status:proposed]

## Summary

`ah agent monitor` is a long-running command that streams Agent Harbor
notifications to the coding agent running in the current session, as
newline-delimited events on stdout. It is the substrate's channel for telling an
agent something it could not have learned by polling: a sibling session stalled, a
spawned session finished or became blocked, or a human or another agent addressed
it directly. The channel is **default-deny** — see § Delivery policy. The
baseline it is measured against is zero notifications, which is what an agent
working with sub-agents gets today and copes with; the parent's context is the
scarce resource, and every line spends it.

It is **not a new notification system**. It is one more `Sink` in
[Notification-Routing.md](Notification-Routing.md) — alongside `WebUiInbox`,
`Webhook`, `Mqtt`, `Push` and `Sms` — so every subsystem that already publishes
through the router reaches agents with no further work, and routing, inbox state,
retraction and escalation semantics are inherited rather than reinvented.

## Motivation

An agent supervising Agent Harbor work has no push channel today. It polls: list
the run directory, tail a pane, re-read a status file, compare CPU time. Polling
is both expensive in context and unreliable in a specific way — the cheap signals
report _absence of teardown_, not progress. A multiplexer pane and a process tree
outlive the work they were doing, so a dead worker looks exactly like a busy one.
A supervising agent has spent most of a working day on a run that produced nothing
after its first minute, because nothing told it otherwise and every signal it
could cheaply read looked healthy.

The events that matter most are also the ones polling cannot see at all: anything
happening on another executor.

## Scope

In scope: delivering notifications the router already produces to an agent
session, and the lifecycle that keeps one monitor per session.

Out of scope: defining new notification types (they are declared by their
publishing subsystems), and the agent-facing observation commands
(`ah session logs|show`, `ah branch resources`), which remain the way an agent
_pulls_ detail after an event tells it where to look.

## The sink

A new `SinkKind::AgentSession` delivers to a live agent session.

| Capability                      | Value                                                                        |
| ------------------------------- | ---------------------------------------------------------------------------- |
| `supports_rich_content`         | `false` — one line per event, so a stream reader can frame it                |
| `supports_attachments`          | `false` — events carry references, not payloads                              |
| `supports_interactive_response` | `false` — an agent responds by running a command, not by replying in-channel |
| `supports_retraction`           | `true` — a retraction is itself an event, carrying the superseded event's id |
| `content_formats`               | JSON                                                                         |

Delivery writes one JSON object per line to the session's monitor. Availability is
whether a monitor is currently attached to that session; when none is, the sink
reports unavailable and the router's normal failover applies, so an unattended
session degrades to the operator's usual channels rather than dropping events.

Retraction matters more here than for a human sink: the router already emits
level-triggered notifications that mirror a current condition (see
`ResourceCleanupSuggested` in
[Task-Resource-Management.md](Task-Resource-Management.md) §6), and an agent that
acts on a stale "clean up X" wastes a turn discovering X is gone.

## Delivery policy — what is admitted

The channel is **default-deny**. This is deliberately the opposite of the
router's usual posture: routes exist to deliver broadly to humans, who can
skim and ignore. An agent cannot. Every delivered line consumes context and
competes with the work the agent is doing, so an event that did not change what
the agent should do next is worse than no event — it is a distraction the agent
pays for twice, once reading it and once reasoning about whether it matters.

Exactly three classes are admitted, and within them only enumerated kinds.
Anything else is routed to human sinks only. A kind is admitted because a
specific detector exists and the parent would otherwise act on stale
information or wait indefinitely — not because a category sounds relevant.

### 1. Halting and stall detection

From the Anti-Halting Monitor
([Agent-Anti-Halting.md](Agent-Anti-Halting.md)): a spawned session, or a command
inside one, has stopped making progress — "Progress Stall Detection: identify
processes producing no output over extended periods" — or has been diagnosed
through the escalation ladder.

This class exists because it is the one thing an agent provably cannot detect for
itself from outside. A stalled session keeps its pane, its process tree and its
workspace, so every cheap external signal stays green. The event carries a
reference to the standardized evidence bundle rather than the bundle itself, so
the agent decides whether to spend context reading it.

Delivered at the point the monitor concludes a stall, not while it escalates: the
ladder's intermediate levels are diagnostic detail, not decisions.

### 2. Progress from sessions this agent spawned

**The baseline is zero.** An agent working with sub-agents today receives no
notifications at all and copes: it launches work, and looks when it decides to
look. That is the comparison every admitted kind must beat, because the parent's
context is the scarce resource being spent. A kind earns a line only if the parent
would otherwise either act on stale information or wait indefinitely.

Admitted kinds are therefore enumerated concretely, not described by category. An
earlier draft of this spec listed things like "a parent-owned resource is at risk"
and "blocked and cannot proceed unattended"; those are removed. They sound
reasonable and have no general detector behind them — there is no mechanism that
can decide, across arbitrary sessions, that a resource is "at risk". A category
that cannot be implemented leaves each publisher to interpret it, which is exactly
how this channel would fill up.

| Kind                        | Detected by                                                              | Why it beats silence                                                                          |
| --------------------------- | ------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------- |
| `session.finished`          | the session reaching a terminal state (succeeded/failed/cancelled)       | The parent is otherwise polling, or worse acting on the assumption that work is still running |
| `session.slow`              | elapsed wall time passing a per-command soft threshold                   | A nudge to go and check; the parent cannot tell slow from stuck from outside                  |
| `workflow.milestone_landed` | a multi-session workflow declaring a milestone boundary (`ah implement`) | The parent's next decision depends on it, and the workflow already knows the boundary         |

`session.slow` is a **soft timeout**, not a diagnosis: it says "this has run longer
than expected, look at it", and deliberately does not try to decide why. That
modesty is what makes it general, and it is also why the speculative categories
above are unnecessary — a session blocked on an approval, wedged on a network
call, or waiting for a credential all present as "taking too long", and the parent
investigates with `ah session logs`. One cheap detector covers the whole class of
things we cannot specifically detect. Class 1 remains the case where the
Anti-Halting Monitor has actually concluded a stall and has evidence to point at.

**Not admitted, with the reasoning recorded so it is not re-litigated:**

- **Commits.** Tempting, because a commit is a real event with a real detector.
  Rejected: a session can commit many times, the parent almost never acts on any
  single one, and the parent can read the branch when it cares. This is the
  nearest miss on the list, and the judgement is that it is still spam.
- Per-tool-call or per-command activity, phase transitions, percent-complete,
  heartbeats, "still working" of any kind.

A session that is progressing normally produces **no** events. Silence means
healthy, and class 1 plus `session.slow` are what make that silence trustworthy —
together they let a parent leave a session alone instead of polling it.

Coalesced by `correlation_id`: a condition that persists updates its existing event
in place rather than emitting again, and clears by retraction when it resolves. A
repeating condition costs one line, not one per pass.

### 3. Messages addressed to this agent

From a human or another agent, where someone is waiting on the recipient:

- an answer to a question this agent asked and parked (async feedback completed,
  see `ah feedback list|respond`),
- a correction or redirection from a Manager Agent
  ([Delegated-Agent-Layer.md](Delegated-Agent-Layer.md)),
- a human's response to a notification this agent raised.

These are admitted unconditionally, because the sender is by construction waiting
for the recipient to act, and because a dropped correction is worse than a noisy
one. This is also the class with the greatest injection exposure — a human message
and a hostile one look alike — so `trust` labelling in § Security is load-bearing
here rather than theoretical.

### Keeping the bar high

The policy is enforced where events are admitted, not left to each publisher's
judgement: a publisher declares its notification kind, and the sink admits a kind
only if it is registered in one of the three classes above. Adding a kind to the
allowlist is a spec change, which is the intended friction — the failure mode for
a channel like this is not a single bad event but a slow accumulation of
individually defensible ones.

## The command

```text
ah agent monitor [--session <id>] [--since <event-id>] [--format json]
```

- Streams events for the current session (resolved from the session environment)
  or an explicit `--session`.
- `--since` replays from a known event id, so a reader that restarts does not
  miss the gap. Events carry monotonic ids per session for exactly this.
- Exits when the session ends, so a supervising reader sees termination as
  end-of-stream rather than silence.
- Writes **only** events to stdout. Diagnostics go to the log file per
  [Logging-Guidelines.md](Logging-Guidelines.md); a stray log line on stdout would
  be parsed as an event.

### Event shape

```json
{
  "id": 41,
  "ts": "2026-09-26T11:03:22Z",
  "kind": "session.failed",
  "severity": "warning",
  "source": "executor:builder-02",
  "summary": "reviewer session ses_01JD8Z exited 1 after 12s",
  "follow_up": "ah session logs ses_01JD8Z --tail 50",
  "trust": "substrate"
}
```

`follow_up` is the single most useful field: it names the command that turns the
event into detail, so a reader does not have to know the observation surface.

## Lifecycle

One monitor per agent session, started when the session starts so no early event
is missed. The session bootstrap owns this — the same component that projects
credentials and injects `IN_AGENT_SHELL` into the agent's environment (see
[Auto-Daemonization.md](Auto-Daemonization.md) §_Detached agent launches for agent
callers_). The monitor's presence is advertised to the agent through the
environment, so the guide can tell an agent how to attach without the agent having
to discover a path.

A session whose monitor dies is not an error: the sink becomes unavailable, the
router fails over, and a replacement monitor may attach later with `--since`.

## Consuming it from a coding agent

The channel is deliberately a line-oriented stream because that is what coding
agents can consume without bespoke integration. Claude Code arms its background
monitor on the process and each stdout line becomes a notification in the
conversation while the agent keeps working; other agents can read the stream
directly or tail the same events from the inbox.

The agent-facing guide
([`ah-lib/guides/Driving-The-AH-CLI.md`](../ah-lib/guides/Driving-The-AH-CLI.md))
documents this as the channel for **system messages from the Agent Harbor
substrate**, explicitly including events from across the fleet of executors — the
class of information an agent cannot obtain by looking at its own machine.

## Per-agent support

The channel needs the agent to **notice an out-of-band event mid-turn**. Some
agents can do this natively; for the rest Agent Harbor supplies the capability
itself, because it sits in two places the agent cannot bypass: it drives the
agent's TUI, and it proxies the agent's LLM traffic.

Support is therefore not "does the agent have a mechanism" but "which of three
delivery paths applies", and the tier must be recorded per agent and version
rather than assumed.

| Tier           | Delivery path                                                          | Provided by                   |
| -------------- | ---------------------------------------------------------------------- | ----------------------------- |
| `native`       | The agent's own mechanism for consuming an out-of-band stream mid-turn | the agent                     |
| `tui-inject`   | Text written into the agent's input as though the user typed it        | Agent Harbor's TUI automation |
| `proxy-inject` | A system note appended to the upstream LLM response                    | the Active Proxy              |
| `none`         | No path; agent sinks unregistered and events reach human sinks only    | —                             |

Claude Code is `native`: it arms a background watcher on a stream and each line
becomes a notification while the agent keeps working. Which of the other supported
agents are `native` is the subject of a survey (§ Determining the tier).

### `tui-inject`

Agent Harbor automates the target agents' TUIs, so it can deliver an event by
typing it into the agent's prompt, using `TaskManagerMessage::InjectInput` on the
PTY it already owns for sessions it spawns.

Direct and universally applicable to interactive TUIs, with one sharp cost: the
injected text is **indistinguishable, to the agent, from the user speaking**. That
makes the framing in § Security a correctness requirement rather than a courtesy —
an unframed injection is an instruction the agent will attribute to its operator.
It also interleaves with whatever the agent is doing, so injection must land at a
prompt boundary rather than mid-composition.

### `proxy-inject`

The Active Proxy already stands between the provider and the agent, and already
substitutes model-visible content: its remit is replacing an invalid item with a
policy-approved correction "before the third-party agent receives or executes it"
([Active-Proxy.md](Active-Proxy.md)). Appending a system note to a response is the
same machinery applied to a different purpose.

The mechanics that make this attractive: the agent receives the note as part of the
response, records it in its history, and carries it in the next request. The model
then processes it as ordinary text and answers — which lands close to what a native
integration produces, without the agent needing any mechanism of its own. Because
every agent's traffic passes the proxy, this is the broadest path available and is
what keeps `none` nearly empty.

Constraints, all of which follow from the proxy's existing discipline:

- **Audit visibility is mandatory.** Active Proxy requires provider-original bytes
  to remain available to the trusted audit path, and explicitly names "hiding the
  provider-original output from trusted audit and incident-response" as a
  non-goal. An injected note is Agent Harbor's own text and MUST be recorded as
  injected, with its notification id, so a later reader can tell what the model
  actually said. A note that is indistinguishable from provider output in the audit
  trail is a defect, not a feature.
- **Inject only at item boundaries.** Never inside a partially streamed structured
  item, and never in place of, or interleaved with, a tool-use item the agent is
  about to execute. The proxy's `write set` discipline applies: the note is a new
  item, not a mutation of an existing one.
- **Never while the agent is in a constrained output mode** (JSON-only, a schema
  -validated tool argument), where an extra item changes the meaning of the
  response rather than adding to it.
- **Worldview convergence still holds.** The note appears in the delivered history
  and therefore in the next provider request; that is the intended mechanism, not
  a divergence to correct.

### Choosing between them

`native` when available. Otherwise `proxy-inject` is preferred over `tui-inject`:
it arrives as content the model reads rather than as speech attributed to the
operator, it does not race the agent's prompt, and it works for headless agents
with no TUI at all. `tui-inject` remains the fallback where the proxy is not in
the path — a bring-your-own-key agent talking directly to a provider, or a session
where the operator disabled proxying.

An agent whose tier is unknown is treated as `none` until surveyed. Failing closed
costs a missed notification; failing open puts unattributed text into an agent's
input or its model's mouth.

### Determining the tier

Two sources, in order of authority:

1. **The agent's own source.** The workspace carries clones of the permissively
   licensed agents under `third-party/` for exactly this kind of question. Source
   is definitive about whether a native mechanism exists.
2. **Captured tool descriptions.** [LLM-Request-Capture.md](LLM-Request-Capture.md)
   records tool-use blocks and per-exchange request metadata, so the tool schemas
   an agent advertises can be read from captures taken through the MITM path
   (`scripts/mitm_dump_addon.py`). This is the only option for closed-source
   agents, where the advertised tool set is the sole evidence of what the agent can
   do.

Only `native` needs surveying. `tui-inject` and `proxy-inject` are properties of
Agent Harbor's own position in the session, so they are available regardless of
what the survey finds — which is why an unsurveyed agent is degraded rather than
unsupported.

The tier belongs in the same per-agent capability record that already carries
credential and fault-injection capabilities
([Fault-Injection-and-Credential-Switching.md](3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md)),
with the same version-pinning discipline: a capability claim is tied to the agent
version it was observed on, and an installed version outside the verified range
degrades rather than assuming the claim still holds.

## Security

This channel writes text into an agent's context, which makes it a
prompt-injection surface — and for the `tui-inject` and `proxy-inject` tiers it
writes into channels the agent otherwise trusts implicitly (its operator's
input, and its model's own response). Two rules follow, and neither is
optional:

1. **Events are data, never instructions.** An agent treats `summary` and
   `source` as reported facts. The guide states this, and the framing carries a
   `trust` field so the distinction is machine-visible rather than a matter of
   prose.
2. **Content from outside the substrate is labelled.** `trust: "substrate"` marks
   an event whose text Agent Harbor generated. Anything quoting an external
   source — a PR title, a webhook body, a chat message, another tenant's
   session — is `trust: "external"` and must be treated as hostile input. A
   notification router that already accepts webhook and chat sources is a direct
   path from an attacker-controlled string into an agent's context if this is
   skipped.

Delivery is scoped to the session's own tenant. The sink resolves its target from
the session record rather than from anything in the notification, so a
notification cannot name another tenant's session as its destination — the same
failure this campaign found in nine chat-install endpoints, where the target
organization was read from the request instead of the authenticated context.

## Implementation gap

- `SinkKind::AgentSession`, its capabilities, and registration in the
  `SinkRegistry`.
- The `ah agent monitor` command and its event framing.
- Per-session monotonic event ids and `--since` replay.
- The session-bootstrap hook that starts one monitor per session and advertises
  it in the agent environment.
- The `trust` field on `Notification`, and labelling at every existing source
  that quotes external content.

## Cross-links

- [Notification-Routing.md](Notification-Routing.md) — the router, sinks, routes,
  inbox state machine and escalation this builds on.
- [Communication-Channels.md](Communication-Channels.md) — the channel
  abstraction beneath the router.
- [Auto-Daemonization.md](Auto-Daemonization.md) — session lifecycle and the
  `IN_AGENT_SHELL` marker.
- [Task-Resource-Management.md](Task-Resource-Management.md) §6 — level-triggered
  cleanup notifications, the first producer that benefits from retraction here.
